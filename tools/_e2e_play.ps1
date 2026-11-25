# End-to-end проверка звука в собранном плеере без участия человека.
#
# Запускает winplayer.exe с треком из командной строки, программно нажимает
# кнопку питания и Play (WM_MOUSEMOVE/WM_LBUTTONDOWN/WM_LBUTTONUP), после чего
# читает winplayer.log и показывает строки аудиодвижка: запустился ли рендер,
# сколько кадров записано в буфер устройства и какой пик сигнала.
#
# Координаты кнопок взяты из design-пространства wp-ui (оно совпадает с
# пикселями полотна 3007x1189) и масштабируются в клиентские пиксели окна.

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\winplayer.exe'),
    [string]$Track = (Join-Path $PSScriptRoot '..\Depeche Mode - Personal Jesus.mp3'),
    [int]$BootWaitMs = 6000,
    [int]$PowerWaitMs = 2600,
    [int]$PlayWaitMs = 5000,
    [int]$PauseWaitMs = 2500,
    [int]$ResumeWaitMs = 5000
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public struct RECT { public int left; public int top; public int right; public int bottom; }

public static class WpWin {
    // Имя класса передаём как IntPtr.Zero: PowerShell превращает $null
    // в пустую строку, и FindWindow("", title) ничего не находит.
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(IntPtr cls, string title);

    [DllImport("user32.dll")]
    public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);

    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);
}
'@

# Design-прямоугольники кнопок (см. кнопки главного окна в wp-ui).
$PowerButton = @(49.0, 50.0, 130.0, 48.0)
$PlayButton = @(2270.0, 909.0, 131.0, 131.0)
$DesignSize = @(3007.0, 1189.0)

function Send-Click {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y)

    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    [void][WpWin]::PostMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)  # WM_MOUSEMOVE
    Start-Sleep -Milliseconds 120
    [void][WpWin]::PostMessage($Hwnd, 0x0201, [IntPtr]1, $lparam)       # WM_LBUTTONDOWN
    Start-Sleep -Milliseconds 80
    [void][WpWin]::PostMessage($Hwnd, 0x0202, [IntPtr]0, $lparam)       # WM_LBUTTONUP
}

function Click-DesignRect {
    param([IntPtr]$Hwnd, [double[]]$Rect, [int]$ClientWidth, [int]$ClientHeight)

    $cx = ($Rect[0] + $Rect[2] / 2.0) * ($ClientWidth / $DesignSize[0])
    $cy = ($Rect[1] + $Rect[3] / 2.0) * ($ClientHeight / $DesignSize[1])
    Write-Host ("  click design {0},{1} -> client {2},{3}" -f ($Rect[0] + $Rect[2] / 2.0), ($Rect[1] + $Rect[3] / 2.0), [int]$cx, [int]$cy)
    Send-Click -Hwnd $Hwnd -X ([int]$cx) -Y ([int]$cy)
}

$Exe = (Resolve-Path $Exe).Path
$Track = (Resolve-Path $Track).Path
$logPath = Join-Path (Split-Path $Exe) 'winplayer.log'

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }

$env:RUST_LOG = 'wp=debug,wp_audio=debug,winplayer=info'
Write-Host "launch: $Exe"
Write-Host "track : $Track"
$process = Start-Process -FilePath $Exe -ArgumentList "`"$Track`"" -WorkingDirectory (Split-Path $Exe) -PassThru
Start-Sleep -Milliseconds $BootWaitMs

$hwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 40 -and $hwnd -eq [IntPtr]::Zero; $i++) {
    $hwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER')
    if ($hwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 250 }
}
if ($hwnd -eq [IntPtr]::Zero) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'main window WINPLAYER not found'
}

$rect = New-Object RECT
[void][WpWin]::GetClientRect($hwnd, [ref]$rect)
$clientWidth = $rect.right - $rect.left
$clientHeight = $rect.bottom - $rect.top
Write-Host "client size: ${clientWidth}x${clientHeight}"

Write-Host 'power on'
Click-DesignRect -Hwnd $hwnd -Rect $PowerButton -ClientWidth $clientWidth -ClientHeight $clientHeight
Start-Sleep -Milliseconds $PowerWaitMs

Write-Host 'play'
Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -ClientWidth $clientWidth -ClientHeight $clientHeight
Start-Sleep -Milliseconds $PlayWaitMs

# Пауза и продолжение: exclusive-поток делает Stop/Reset, а затем снова Start —
# именно на этом пути драйвер раньше отдавал AUDCLNT_E_BUFFER_TOO_LARGE.
Write-Host 'pause'
Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -ClientWidth $clientWidth -ClientHeight $clientHeight
Start-Sleep -Milliseconds $PauseWaitMs

Write-Host 'resume'
Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -ClientWidth $clientWidth -ClientHeight $clientHeight
Start-Sleep -Milliseconds $ResumeWaitMs

Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 600

if (-not (Test-Path $logPath)) { throw "log not found: $logPath" }

$patterns = 'render started|frames rendered|pure silence|idle \(paused\)|Playback:|open_entry|WASAPI|exclusive|error|ERROR|warn'
Write-Host ''
Write-Host "--- $logPath (filtered) ---"
Get-Content -LiteralPath $logPath | Select-String -Pattern $patterns | ForEach-Object { $_.Line }
Write-Host '--- end ---'

# Итог одной строкой: сбои буфера — это как раз то, из-за чего раньше
# пропадал звук при идущем таймере.
$logLines = Get-Content -LiteralPath $logPath
$renderStarts = @($logLines | Select-String -Pattern 'render started').Count
$frames = @($logLines | Select-String -Pattern 'frames rendered \((\d+\.\d)s\), peak (\d+\.\d+)' -AllMatches)
$bad = @($logLines | Select-String -Pattern 'GetBuffer|giving up|0x8889|failed')
Write-Host ''
Write-Host ("summary: render starts = {0}, level reports = {1}, buffer errors = {2}" -f $renderStarts, $frames.Count, $bad.Count)
if ($bad.Count -gt 0) {
    Write-Host 'RESULT: FAIL (buffer errors)'
    $bad | ForEach-Object { $_.Line }
} else {
    Write-Host 'RESULT: OK (no buffer errors)'
}
