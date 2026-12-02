# End-to-end проверка автоматического перехода на следующий трек.
#
# Запускает winplayer.exe с двумя короткими видеофайлами, включает прибор и
# жмёт Play. Первый файл доигрывает до конца — приложение обязано само
# открыть второй (`Auto-advancing to track index N` + `open_entry`) и начать
# его играть. Проверка ловит гонку `finished()`/`check_finished`: раньше
# аудиопоток успевал снять `playing` первым, и автопереход не срабатывал.
#
# Запуск: pwsh -File tools/_e2e_autoadvance.ps1

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\debug\winplayer.exe'),
    [string[]]$Tracks = @(
        'E:\Media\присед с сугробом.mp4',
        'E:\Media\Видео пугалка слабонервным не смотреть.mp4'
    ),
    [int]$ReadyTimeoutSec = 45,
    [int]$AdvanceTimeoutSec = 60
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public struct RECT { public int left; public int top; public int right; public int bottom; }

public static class WpWin {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(IntPtr cls, string title);

    [DllImport("user32.dll")]
    public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);

    [DllImport("user32.dll")]
    public static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);

    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    public static extern bool SetProcessDpiAwarenessContext(IntPtr value);

    [DllImport("user32.dll")]
    public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
}
'@

[void][WpWin]::SetProcessDpiAwarenessContext([IntPtr]-4)
[void][WpWin]::SetThreadDpiAwarenessContext([IntPtr]-4)

$DesignSize = @(3007.0, 1189.0)
$PowerButton = @(49.0, 50.0, 130.0, 48.0)
$PlayButton = @(2270.0, 909.0, 131.0, 131.0)

function Send-Click {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y)

    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    [void][WpWin]::SendMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)
    Start-Sleep -Milliseconds 80
    [void][WpWin]::SendMessage($Hwnd, 0x0201, [IntPtr]1, $lparam)
    Start-Sleep -Milliseconds 60
    [void][WpWin]::SendMessage($Hwnd, 0x0202, [IntPtr]0, $lparam)
}

function Click-DesignRect {
    param([IntPtr]$Hwnd, [double[]]$Rect, [int]$Width, [int]$Height)

    $cx = [int](($Rect[0] + $Rect[2] / 2.0) * ($Width / $DesignSize[0]))
    $cy = [int](($Rect[1] + $Rect[3] / 2.0) * ($Height / $DesignSize[1]))
    Send-Click -Hwnd $Hwnd -X $cx -Y $cy
}

function Wait-LogPattern {
    param([string]$Path, [string]$Pattern, [int]$TimeoutSec)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if (Test-Path $Path) {
            $m = Select-String -Path $Path -Pattern $Pattern -ErrorAction SilentlyContinue |
                Select-Object -Last 1
            if ($m) { return $m.Line }
        }
        Start-Sleep -Milliseconds 250
    }
    return $null
}

# Физический клиентский размер: GetClientRect у DPI-виртуализированного
# процесса отдаёт логические пиксели, а приложение пишет фактический размер
# поверхности в строке `renderer ready`.
function Get-PhysicalMainSize {
    param([IntPtr]$Hwnd, [string]$LogPath)

    $rect = New-Object RECT
    [void][WpWin]::GetClientRect($Hwnd, [ref]$rect)
    $rawW = $rect.right - $rect.left
    $rawH = $rect.bottom - $rect.top
    $scaleX = 1.0
    $scaleY = 1.0
    if (Test-Path $LogPath) {
        $line = Select-String -Path $LogPath -Pattern 'renderer ready:.*surface=(\d+)x(\d+)' |
            Select-Object -First 1
        if ($line -and $line.Matches.Count -gt 0) {
            $physW = [int]$line.Matches[0].Groups[1].Value
            $physH = [int]$line.Matches[0].Groups[2].Value
            if ($rawW -gt 0) { $scaleX = $physW / $rawW }
            if ($rawH -gt 0) { $scaleY = $physH / $rawH }
        }
    }
    return @([int]($rawW * $scaleX), [int]($rawH * $scaleY))
}

$Exe = (Resolve-Path $Exe).Path
$Tracks = @($Tracks | ForEach-Object { (Resolve-Path $_).Path })
$logPath = Join-Path (Split-Path $Exe) 'winplayer.log'

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }

$env:RUST_LOG = 'wp=debug,wp_audio=debug,winplayer=info'
Write-Host "launch: $Exe"
foreach ($track in $Tracks) { Write-Host "track : $track" }
$arguments = ($Tracks | ForEach-Object { "`"$_`"" }) -join ' '
$process = Start-Process -FilePath $Exe -ArgumentList $arguments -WorkingDirectory (Split-Path $Exe) -PassThru

try {
    $hwnd = [IntPtr]::Zero
    for ($i = 0; $i -lt 100 -and $hwnd -eq [IntPtr]::Zero; $i++) {
        $hwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER')
        if ($hwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 }
    }
    if ($hwnd -eq [IntPtr]::Zero) { throw 'main window WINPLAYER not found' }
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'WINPLAYER ready' -TimeoutSec $ReadyTimeoutSec)) {
        throw 'main renderer did not become ready'
    }
    Start-Sleep -Milliseconds 800

    $size = Get-PhysicalMainSize -Hwnd $hwnd -LogPath $logPath
    Write-Host "client size: $($size[0])x$($size[1])"
    [void][WpWin]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 250

    Write-Host 'power on'
    Click-DesignRect -Hwnd $hwnd -Rect $PowerButton -Width $size[0] -Height $size[1]
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'Power: on' -TimeoutSec 8)) {
        throw 'power did not turn on'
    }
    Start-Sleep -Milliseconds 2600

    Write-Host 'play'
    Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -Width $size[0] -Height $size[1]
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'Playback: playing' -TimeoutSec 15)) {
        throw 'playback did not start'
    }
    # Первый файл короткий: ждём, пока он доиграет и приложение само откроет
    # следующий. Ключевые строки — решение `handle_track_end`.
    Write-Host 'waiting for the end of the first track'
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'Track ended' -TimeoutSec $AdvanceTimeoutSec)) {
        throw 'first track did not end'
    }
    $advance = Wait-LogPattern -Path $logPath -Pattern 'Auto-advancing to track index' -TimeoutSec 15
    if (-not $advance) {
        Write-Host 'RESULT: FAIL (track ended, but the player did not advance)'
        exit 1
    }
    Write-Host "  $advance"
    $opened = Wait-LogPattern -Path $logPath -Pattern 'open_entry: index=' -TimeoutSec 20
    if (-not $opened) {
        Write-Host 'RESULT: FAIL (next entry was not opened)'
        exit 1
    }
    $log = Get-Content -LiteralPath $logPath
    $opens = @($log | Select-String -Pattern 'open_entry: index=').Count
    $playing = @($log | Select-String -Pattern 'Playback: playing').Count
    Write-Host ''
    Write-Host "summary: open_entry = $opens, playing = $playing"
    if ($opens -lt 2 -or $playing -lt 2) {
        Write-Host 'RESULT: FAIL (next track did not start playing)'
        exit 1
    }
    Write-Host 'RESULT: OK (auto-advance to the next track works)'
    exit 0
}
finally {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
}

