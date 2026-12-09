# End-to-end проверка звука в собранном плеере без участия человека.
#
# Запускает winplayer.exe с треком из командной строки, программно нажимает
# кнопку питания и Play (WM_MOUSEMOVE/WM_LBUTTONDOWN/WM_LBUTTONUP), после чего
# читает winplayer.log и показывает строки аудиодвижка: запустился ли рендер,
# сколько кадров записано в буфер устройства и какой пик сигнала.
#
# Координаты кнопок взяты из design-пространства wp-ui (оно совпадает с
# пикселями полотна 3007x1189) и масштабируются в клиентские пиксели окна.
#
# Скрипт ждёт в журнале `WINPLAYER ready`, а не фиксированную паузу: полная
# загрузка спрайтов занимает десятки секунд, и клик «питания» до готовности
# рендера терялся. Физический клиентский размер берётся из строки
# `renderer ready: ... surface=WxH`: GetClientRect у DPI-виртуализированного
# процесса отдаёт логические пиксели, и на 150 % DPI клики бьют мимо кнопок.

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\winplayer.exe'),
    [string]$Track = (Join-Path $PSScriptRoot '..\Depeche Mode - Personal Jesus.mp3'),
    [int]$ReadyTimeoutSec = 45,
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
    public static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);

    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    public static extern bool SetProcessDpiAwarenessContext(IntPtr value);

    [DllImport("user32.dll")]
    public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
}
'@

# Без этого на 150 % DPI клиентские размеры приходят виртуализированными
# (752x297 вместо 1128x446), и клики бьют мимо кнопок.
[void][WpWin]::SetProcessDpiAwarenessContext([IntPtr]-4)
[void][WpWin]::SetThreadDpiAwarenessContext([IntPtr]-4)

# Design-прямоугольники кнопок (см. кнопки главного окна в wp-ui).
$PowerButton = @(49.0, 50.0, 130.0, 48.0)
$PlayButton = @(2270.0, 909.0, 131.0, 131.0)
$DesignSize = @(3007.0, 1189.0)

function Send-Click {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y)

    # SendMessage, а не PostMessage: в тесте окно может быть не в фокусе, и
    # сообщение из очереди не доходит до обработчика. Синхронный вызов
    # гарантирует, что клик обработан до возврата.
    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    [void][WpWin]::SendMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)  # WM_MOUSEMOVE
    Start-Sleep -Milliseconds 120
    [void][WpWin]::SendMessage($Hwnd, 0x0201, [IntPtr]1, $lparam)       # WM_LBUTTONDOWN
    Start-Sleep -Milliseconds 80
    [void][WpWin]::SendMessage($Hwnd, 0x0202, [IntPtr]0, $lparam)       # WM_LBUTTONUP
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

# Физический клиентский размер главного окна. На DPI-виртуализированном
# процессе GetClientRect отдаёт логические пиксели, а приложение пишет в лог
# фактический размер поверхности — по нему и считаем коэффициент.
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
    return @([int]($rawW * $scaleX), [int]($rawH * $scaleY), $scaleX, $scaleY)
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

$hwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 100 -and $hwnd -eq [IntPtr]::Zero; $i++) {
    $hwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER')
    if ($hwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 }
}
if ($hwnd -eq [IntPtr]::Zero) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'main window WINPLAYER not found'
}

# Ждём именно готовности рендера: фиксированная пауза после запуска на
# медленной машине заканчивается раньше, чем окно начнёт принимать клики.
if (-not (Wait-LogPattern -Path $logPath -Pattern 'WINPLAYER ready' -TimeoutSec $ReadyTimeoutSec)) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'main renderer did not become ready'
}
Start-Sleep -Milliseconds 800

$mainSize = Get-PhysicalMainSize -Hwnd $hwnd -LogPath $logPath
$clientWidth = $mainSize[0]
$clientHeight = $mainSize[1]
Write-Host "client size: ${clientWidth}x${clientHeight} (scale $($mainSize[2])x$($mainSize[3]))"
[void][WpWin]::SetForegroundWindow($hwnd)
Start-Sleep -Milliseconds 250

Write-Host 'power on'
Click-DesignRect -Hwnd $hwnd -Rect $PowerButton -ClientWidth $clientWidth -ClientHeight $clientHeight
if (-not (Wait-LogPattern -Path $logPath -Pattern 'Power: on' -TimeoutSec 6)) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'power did not turn on'
}
Start-Sleep -Milliseconds $PowerWaitMs

Write-Host 'play'
Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -ClientWidth $clientWidth -ClientHeight $clientHeight
if (-not (Wait-LogPattern -Path $logPath -Pattern 'Playback: playing' -TimeoutSec 8)) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw 'playback did not start'
}
Start-Sleep -Milliseconds $PlayWaitMs

# Пауза и продолжение: exclusive-клиент теперь остаётся запущенным и на паузе
# рендерит цифровую тишину. Перезапуска на этом пути быть не должно — раньше
# Stop/Reset+Start и давали задержку щелчков «Ноты» и могли срезать эффект.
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
$keptRunning = @($logLines | Select-String -Pattern 'device kept running').Count
$frames = @($logLines | Select-String -Pattern 'frames rendered \(\d+\.\d+s\).*peak \d+\.\d+' -AllMatches)
$bad = @($logLines | Select-String -Pattern 'GetBuffer|giving up|0x8889|failed')
$powerOn = @($logLines | Select-String -Pattern 'Power: on').Count
$paused = @($logLines | Select-String -Pattern 'Playback: paused').Count
$playing = @($logLines | Select-String -Pattern 'Playback: playing').Count
Write-Host ''
Write-Host ("summary: power = {0}, playing = {1}, paused = {2}, render starts = {3}, kept-running idle = {4}, level reports = {5}, buffer errors = {6}" -f $powerOn, $playing, $paused, $renderStarts, $keptRunning, $frames.Count, $bad.Count)
if ($bad.Count -gt 0) {
    Write-Host 'RESULT: FAIL (buffer errors)'
    $bad | ForEach-Object { $_.Line }
} elseif ($powerOn -lt 1 -or $playing -lt 2 -or $paused -lt 1 -or $renderStarts -ne 1 -or $keptRunning -lt 1) {
    Write-Host 'RESULT: FAIL (playback did not reach playing/paused/resumed state, or pause restarted the device)'
} else {
    Write-Host 'RESULT: OK (no buffer errors, pause kept the device running)'
}
