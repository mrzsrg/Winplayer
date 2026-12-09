# E2E: тишина при перемотке в режиме «Нота».
#
# Запускает winplayer.exe, включает питание, режим кассеты, открывает «Ноту»,
# запускает трек и включает перемотку (Next). Во время перемотки пишет
# лупбэк системного вывода (virtual-audio-capturer) и потом ищет в записи
# паузы тишины. Параллельно смотрит журнал на reopen устройства.
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\winplayer.exe'),
    [int]$RewindSec = 45,
    [string]$CapWav = (Join-Path $PSScriptRoot '_tmp\rewind_cap.wav'),
    [string]$FFMPEG = 'ffmpeg'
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
    public static extern bool SetThreadDpiAwarenessContext(IntPtr value);

    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool EnumWindows(EnumWindowsProc proc, IntPtr lParam);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern int GetWindowText(IntPtr hWnd, System.Text.StringBuilder text, int maxCount);

    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hWnd);

    public static IntPtr FindByPrefix(string prefix) {
        IntPtr result = IntPtr.Zero;
        EnumWindows((h, l) => {
            var sb = new System.Text.StringBuilder(512);
            GetWindowText(h, sb, sb.Capacity);
            if (sb.ToString().StartsWith(prefix) && IsWindowVisible(h)) {
                result = h;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return result;
    }
}
'@

[void][WpWin]::SetProcessDpiAwarenessContext([IntPtr]-4)
[void][WpWin]::SetThreadDpiAwarenessContext([IntPtr]-4)

# Design-прямоугольники (см. wp-ui): главное окно 3007x1189, «Нота» 2564x2705.
$MainPower = @(49.0, 50.0, 130.0, 48.0)
$MainKassette = @(103.0, 1033.0, 50.0, 50.0)
$NotaPlay = @(518.0, 1594.0, 130.0, 248.0)
$NotaNext = @(663.0, 1594.0, 125.0, 262.0)
$MainDesign = @(3007.0, 1189.0)
$NotaDesign = @(2564.0, 2705.0)

function Send-Click {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y, [switch]$Right)

    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    $down = if ($Right) { 0x0204 } else { 0x0201 }
    $up = if ($Right) { 0x0205 } else { 0x0202 }
    [void][WpWin]::SendMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)
    Start-Sleep -Milliseconds 120
    [void][WpWin]::SendMessage($Hwnd, $down, [IntPtr]1, $lparam)
    Start-Sleep -Milliseconds 80
    [void][WpWin]::SendMessage($Hwnd, $up, [IntPtr]0, $lparam)
}

function Wait-LogPattern {
    param([string]$Path, [string]$Pattern, [int]$TimeoutSec)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if (Test-Path $Path) {
            $m = Select-String -Path $Path -Pattern $Pattern -ErrorAction SilentlyContinue | Select-Object -Last 1
            if ($m) { return $m.Line }
        }
        Start-Sleep -Milliseconds 250
    }
    return $null
}

function Get-PhysicalSize {
    param([IntPtr]$Hwnd, [string]$LogPattern)

    $rect = New-Object RECT
    [void][WpWin]::GetClientRect($Hwnd, [ref]$rect)
    $rawW = $rect.right - $rect.left
    $rawH = $rect.bottom - $rect.top
    $scaleX = 1.0
    $scaleY = 1.0
    if (Test-Path $script:LogPath) {
        $line = Select-String -Path $script:LogPath -Pattern $LogPattern | Select-Object -Last 1
        if ($line -and $line.Matches.Count -gt 0) {
            $physW = [int]$line.Matches[0].Groups[1].Value
            $physH = [int]$line.Matches[0].Groups[2].Value
            if ($rawW -gt 0) { $scaleX = $physW / $rawW }
            if ($rawH -gt 0) { $scaleY = $physH / $rawH }
        }
    }
    return @([int]($rawW * $scaleX), [int]($rawH * $scaleY))
}

function Click-DesignRect {
    param([IntPtr]$Hwnd, [double[]]$Rect, [double[]]$Design, [int]$ClientWidth, [int]$ClientHeight, [switch]$Right)

    $cx = ($Rect[0] + $Rect[2] / 2.0) * ($ClientWidth / $Design[0])
    $cy = ($Rect[1] + $Rect[3] / 2.0) * ($ClientHeight / $Design[1])
    Write-Host ("  click design {0},{1} -> client {2},{3}{4}" -f [int]($Rect[0] + $Rect[2] / 2.0), [int]($Rect[1] + $Rect[3] / 2.0), [int]$cx, [int]$cy, $(if ($Right) { ' (right)' } else { '' }))
    Send-Click -Hwnd $Hwnd -X ([int]$cx) -Y ([int]$cy) -Right:$Right
}

$Exe = (Resolve-Path $Exe).Path
$script:LogPath = Join-Path (Split-Path $Exe) 'winplayer.log'

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $script:LogPath) { Remove-Item -LiteralPath $script:LogPath -Force }
New-Item -ItemType Directory -Force -Path (Split-Path $CapWav) | Out-Null

# Запись лупбэка идёт весь тест (с запасом по времени).
$recDur = $RewindSec + 60
$ffmpeg = Start-Process -FilePath $FFMPEG -ArgumentList @(
    '-hide_banner', '-y', '-f', 'dshow',
    '-i', 'audio=virtual-audio-capturer',
    '-t', "$recDur", '-ac', '2', '-ar', '48000', $CapWav
) -WindowStyle Hidden -PassThru

Write-Host "launch: $Exe"
$process = Start-Process -FilePath $Exe -WorkingDirectory (Split-Path $Exe) -PassThru

$hwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 100 -and $hwnd -eq [IntPtr]::Zero; $i++) {
    $hwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER')
    if ($hwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 }
}
if ($hwnd -eq [IntPtr]::Zero) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'main window WINPLAYER not found'
}

if (-not (Wait-LogPattern -Path $script:LogPath -Pattern 'WINPLAYER ready' -TimeoutSec 60)) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'main renderer did not become ready'
}
Start-Sleep -Milliseconds 800

$mainSize = Get-PhysicalSize -Hwnd $hwnd -LogPattern 'renderer ready:.*surface=(\d+)x(\d+)'
[void][WpWin]::SetForegroundWindow($hwnd)
Start-Sleep -Milliseconds 250
Write-Host 'power on'
Click-DesignRect -Hwnd $hwnd -Rect $MainPower -Design $MainDesign -ClientWidth $mainSize[0] -ClientHeight $mainSize[1]
if (-not (Wait-LogPattern -Path $script:LogPath -Pattern 'Power: on' -TimeoutSec 8)) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'power did not turn on'
}
Start-Sleep -Milliseconds 1500

Write-Host 'kassette mode'
Click-DesignRect -Hwnd $hwnd -Rect $MainKassette -Design $MainDesign -ClientWidth $mainSize[0] -ClientHeight $mainSize[1]
if (-not (Wait-LogPattern -Path $script:LogPath -Pattern 'kassette mode: on' -TimeoutSec 8)) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'kassette mode did not turn on'
}
Start-Sleep -Milliseconds 800

$kassHwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 50 -and $kassHwnd -eq [IntPtr]::Zero; $i++) {
    $kassHwnd = [WpWin]::FindByPrefix('WINPLAYER CASSETTE')
    if ($kassHwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 }
}
if ($kassHwnd -eq [IntPtr]::Zero) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'kassette window not found'
}
Write-Host 'open nota (right-click on kassette)'
Click-DesignRect -Hwnd $kassHwnd -Rect @(752.0, 504.0, 0.0, 0.0) -Design @(1504.0, 1008.0) -ClientWidth 1504 -ClientHeight 1008 -Right
if (-not (Wait-LogPattern -Path $script:LogPath -Pattern 'nota' -TimeoutSec 3)) { Start-Sleep -Milliseconds 1500 }

$notaHwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 50 -and $notaHwnd -eq [IntPtr]::Zero; $i++) {
    $notaHwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER NOTA-203')
    if ($notaHwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 }
}
if ($notaHwnd -eq [IntPtr]::Zero) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'nota window not found'
}
Start-Sleep -Milliseconds 1500

$notaSize = Get-PhysicalSize -Hwnd $notaHwnd -LogPattern 'renderer ready:.*surface=(\d+)x(\d+)'
Write-Host ("nota client: {0}x{1}" -f $notaSize[0], $notaSize[1])
[void][WpWin]::SetForegroundWindow($notaHwnd)
Start-Sleep -Milliseconds 250

Write-Host 'nota play'
Click-DesignRect -Hwnd $notaHwnd -Rect $NotaPlay -Design $NotaDesign -ClientWidth $notaSize[0] -ClientHeight $notaSize[1]
if (-not (Wait-LogPattern -Path $script:LogPath -Pattern 'Playback: playing' -TimeoutSec 8)) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'playback did not start'
}
Start-Sleep -Milliseconds 2000

Write-Host "rewind (Next) for $RewindSec s"
$rewindStart = Get-Date
Click-DesignRect -Hwnd $notaHwnd -Rect $NotaNext -Design $NotaDesign -ClientWidth $notaSize[0] -ClientHeight $notaSize[1]
if (-not (Wait-LogPattern -Path $script:LogPath -Pattern 'rewind.mp3' -TimeoutSec 5)) {
    Write-Host 'WARNING: rewind effect not seen in log'
}
Start-Sleep -Seconds $RewindSec
Write-Host ("rewind window: {0} .. {1}" -f $rewindStart.ToString('HH:mm:ss'), (Get-Date).ToString('HH:mm:ss'))

Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
Wait-Process -Id $ffmpeg.Id -Timeout 90 -ErrorAction SilentlyContinue

if (-not (Test-Path $CapWav)) { throw "capture not written: $CapWav" }

Write-Host ''
Write-Host '--- silence detect in capture ---'
& $FFMPEG -hide_banner -i $CapWav -af silencedetect=noise=-45dB:d=0.15 -f null - 2>&1 |
    Select-String -Pattern 'silence_(start|end)|Duration' | ForEach-Object { $_.Line }

Write-Host ''
Write-Host '--- log: audio events ---'
Get-Content -LiteralPath $script:LogPath |
    Select-String -Pattern 'Opening audio file|render started|render stopped|idle \(paused\)|rewind|Effect|frames rendered|pure silence|open_entry|Playback:' |
    ForEach-Object { $_.Line }