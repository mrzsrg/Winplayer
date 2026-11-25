# Живая проверка автопереключения вывода при старте/закрытии программы записи.
#
# OBS захватывает звук через loopback общего микшера Windows, а exclusive-режим
# забирает устройство монопольно — в записи была бы тишина. Поэтому плеер сам
# переходит на shared, пока в системе живёт процесс из списка
# `crates/wp-audio/src/capture.rs`, и возвращается на exclusive, когда тот
# закрывается.
#
# Проверка без настоящего OBS: копия `timeout.exe` под именем `obs64.exe`
# (детектор сравнивает только имя файла) держит «программу записи» запущенной,
# затем убивается.
#
# Ожидаемый лог:
#   1. старт с живым `obs64.exe`  -> «Recording mode: shared output because a
#      capture app is running» и ни одной строки «WASAPI exclusive:»
#   2. `obs64.exe` закрыт          -> «Capture app closed: obs64.exe» и
#      «Output mode: SharedForCapture, reopened at …s» + «WASAPI exclusive: …»
#
# Запуск: pwsh -File tools/_capture_switch.ps1

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\winplayer.exe'),
    [string]$Track = (Join-Path $PSScriptRoot '..\Depeche Mode - Personal Jesus.mp3'),
    [int]$BootWaitMs = 6000,
    [int]$PowerWaitMs = 2600,
    [int]$PlayWaitMs = 6000,
    [int]$SwitchWaitMs = 8000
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
    Send-Click -Hwnd $Hwnd -X ([int]$cx) -Y ([int]$cy)
}


$Exe = (Resolve-Path $Exe).Path
$Track = (Resolve-Path $Track).Path
$exeDir = Split-Path $Exe
$logPath = Join-Path $exeDir 'winplayer.log'
$fakeObs = Join-Path $exeDir 'obs64.exe'

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }

# «Программа записи»: копия timeout.exe под именем obs64.exe.
Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\timeout.exe') -Destination $fakeObs -Force
$capture = Start-Process -FilePath $fakeObs -ArgumentList '/t', '180', '/nobreak' -WindowStyle Hidden -PassThru
Start-Sleep -Milliseconds 600
Write-Host ("fake capture app: {0} (pid {1})" -f $fakeObs, $capture.Id)

$env:RUST_LOG = 'wp=debug,wp_audio=debug,winplayer=info'
$process = Start-Process -FilePath $Exe -ArgumentList "`"$Track`"" -WorkingDirectory $exeDir -PassThru
Start-Sleep -Milliseconds $BootWaitMs

$hwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 40 -and $hwnd -eq [IntPtr]::Zero; $i++) {
    $hwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER')
    if ($hwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 250 }
}
if ($hwnd -eq [IntPtr]::Zero) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    Stop-Process -Id $capture.Id -Force -ErrorAction SilentlyContinue
    throw 'main window WINPLAYER not found'
}

$rect = New-Object RECT
[void][WpWin]::GetClientRect($hwnd, [ref]$rect)
$clientWidth = $rect.right - $rect.left
$clientHeight = $rect.bottom - $rect.top

Click-DesignRect -Hwnd $hwnd -Rect $PowerButton -ClientWidth $clientWidth -ClientHeight $clientHeight
Start-Sleep -Milliseconds $PowerWaitMs
Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -ClientWidth $clientWidth -ClientHeight $clientHeight
Start-Sleep -Milliseconds $PlayWaitMs

Write-Host ''
Write-Host '--- playback with capture app running (exclusive must be off) ---'
Get-Content -LiteralPath $logPath | Select-String -Pattern 'Recording mode|Capture app|WASAPI exclusive|Playback:' | ForEach-Object { $_.Line }

Write-Host ''
Write-Host 'closing fake capture app, waiting for exclusive reopen'
Stop-Process -Id $capture.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds $SwitchWaitMs

Write-Host ''
Write-Host '--- after capture app closed (exclusive must be back) ---'
Get-Content -LiteralPath $logPath | Select-String -Pattern 'Capture app|Output mode|WASAPI exclusive|Playback:' | ForEach-Object { $_.Line }

# Обратное направление: OBS запускают посреди трека, когда играет exclusive.
Write-Host ''
Write-Host 'starting fake capture app again, waiting for shared reopen'
$capture = Start-Process -FilePath $fakeObs -ArgumentList '/t', '180', '/nobreak' -WindowStyle Hidden -PassThru
Start-Sleep -Milliseconds $SwitchWaitMs

Write-Host ''
Write-Host '--- after capture app started mid-track (shared must be back) ---'
Get-Content -LiteralPath $logPath | Select-String -Pattern 'Capture app|Output mode|WASAPI exclusive|Playback:' | ForEach-Object { $_.Line }

Stop-Process -Id $capture.Id -Force -ErrorAction SilentlyContinue
Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 400
Remove-Item -LiteralPath $fakeObs -Force -ErrorAction SilentlyContinue

# Итог по логу: до закрытия «программы записи» exclusive-строк быть не должно,
# после — строка переоткрытия на exclusive, а на повторном запуске — на shared.
$lines = @(Get-Content -LiteralPath $logPath)
$closeIndex = -1
$detectIndex = -1
for ($i = 0; $i -lt $lines.Count; $i++) {
    if ($lines[$i] -match 'Capture app closed') { $closeIndex = $i }
    if ($closeIndex -ge 0 -and $i -gt $closeIndex -and $lines[$i] -match 'Capture app detected') { $detectIndex = $i }
}
if ($closeIndex -lt 0) { throw 'log has no "Capture app closed" line' }

$beforeClose = $lines[0..$closeIndex]
$between = if ($detectIndex -ge 0) { $lines[$closeIndex..$detectIndex] } else { @() }
$afterDetect = if ($detectIndex -ge 0) { $lines[$detectIndex..($lines.Count - 1)] } else { @() }

$sharedAtStart = @($beforeClose | Select-String -Pattern 'Recording mode: shared output because a capture app').Count
$exclusiveBefore = @($beforeClose | Select-String -Pattern 'WASAPI exclusive:').Count
$toExclusive = @($between | Select-String -Pattern 'Output mode: shared -> exclusive, reopened at').Count
$exclusiveBetween = @($between | Select-String -Pattern 'WASAPI exclusive:').Count
$toShared = @($afterDetect | Select-String -Pattern 'Output mode: exclusive -> shared, reopened at').Count
$exclusiveAfterDetect = @($afterDetect | Select-String -Pattern 'WASAPI exclusive:').Count

Write-Host ''
Write-Host ("summary: shared-at-start={0}, exclusive-before-close={1}, reopen-exclusive={2}, exclusive-between={3}, reopen-shared={4}, exclusive-after-detect={5}" -f `
    $sharedAtStart, $exclusiveBefore, $toExclusive, $exclusiveBetween, $toShared, $exclusiveAfterDetect)
if ($sharedAtStart -ge 1 -and $exclusiveBefore -eq 0 -and $toExclusive -ge 1 -and $exclusiveBetween -ge 1 -and $toShared -ge 1) {
    Write-Host 'RESULT: OK (shared while recording, exclusive after closing, shared again on restart)'
} else {
    Write-Host 'RESULT: FAIL'
}
