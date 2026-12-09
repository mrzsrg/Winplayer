# E2E: удержание NEXT в главном окне — как звучит и что логирует движок.
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\winplayer.exe'),
    [int]$HoldMs = 2000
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
}
'@

[void][WpWin]::SetProcessDpiAwarenessContext([IntPtr]-4)
[void][WpWin]::SetThreadDpiAwarenessContext([IntPtr]-4)

$PowerButton = @(49.0, 50.0, 130.0, 48.0)
$PlayButton = @(2270.0, 909.0, 131.0, 131.0)
$NextButton = @(2505.0, 909.0, 131.0, 131.0)
$DesignSize = @(3007.0, 1189.0)

function Send-Mouse {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y, [uint32]$Msg)
    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    [void][WpWin]::SendMessage($Hwnd, $Msg, [IntPtr]1, $lparam)
}

function Click-DesignRect {
    param([IntPtr]$Hwnd, [double[]]$Rect, [int]$ClientWidth, [int]$ClientHeight)
    $cx = [int](($Rect[0] + $Rect[2] / 2.0) * ($ClientWidth / $DesignSize[0]))
    $cy = [int](($Rect[1] + $Rect[3] / 2.0) * ($ClientHeight / $DesignSize[1]))
    [void][WpWin]::SendMessage($Hwnd, 0x0200, [IntPtr]::Zero, [IntPtr](($cy -shl 16) -bor ($cx -band 0xFFFF)))
    Start-Sleep -Milliseconds 120
    Send-Mouse -Hwnd $Hwnd -X $cx -Y $cy -Msg 0x0201
    Start-Sleep -Milliseconds 80
    Send-Mouse -Hwnd $Hwnd -X $cx -Y $cy -Msg 0x0202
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

$Exe = (Resolve-Path $Exe).Path
$logPath = Join-Path (Split-Path $Exe) 'winplayer.log'

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }

$env:RUST_LOG = 'wp=debug,wp_audio=debug,winplayer=info'
$process = Start-Process -FilePath $Exe -WorkingDirectory (Split-Path $Exe) -PassThru

$hwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 100 -and $hwnd -eq [IntPtr]::Zero; $i++) {
    $hwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER')
    if ($hwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 }
}
if ($hwnd -eq [IntPtr]::Zero) { throw 'main window not found' }
if (-not (Wait-LogPattern -Path $logPath -Pattern 'WINPLAYER ready' -TimeoutSec 60)) { throw 'renderer not ready' }
Start-Sleep -Milliseconds 800

$rect = New-Object RECT
[void][WpWin]::GetClientRect($hwnd, [ref]$rect)
$rawW = $rect.right - $rect.left
$rawH = $rect.bottom - $rect.top
$scaleX = 1.0; $scaleY = 1.0
$line = Select-String -Path $logPath -Pattern 'renderer ready:.*surface=(\d+)x(\d+)' | Select-Object -First 1
if ($line) {
    $scaleX = [int]$line.Matches[0].Groups[1].Value / $rawW
    $scaleY = [int]$line.Matches[0].Groups[2].Value / $rawH
}
$clientW = [int]($rawW * $scaleX)
$clientH = [int]($rawH * $scaleY)
[void][WpWin]::SetForegroundWindow($hwnd)

Write-Host 'power on'
Click-DesignRect -Hwnd $hwnd -Rect $PowerButton -ClientWidth $clientW -ClientHeight $clientH
if (-not (Wait-LogPattern -Path $logPath -Pattern 'Power: on' -TimeoutSec 8)) { throw 'power off' }
Start-Sleep -Milliseconds 1500

Write-Host 'play'
Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -ClientWidth $clientW -ClientHeight $clientH
if (-not (Wait-LogPattern -Path $logPath -Pattern 'Playback: playing' -TimeoutSec 8)) { throw 'not playing' }
Start-Sleep -Milliseconds 3000

if ($HoldMs -ge 0) {
    Write-Host "hold Next for $HoldMs ms"
    $rect = New-Object RECT
    [void][WpWin]::GetClientRect($hwnd, [ref]$rect)
    $cx = [int](($NextButton[0] + $NextButton[2] / 2.0) * ($clientW / $DesignSize[0]))
    $cy = [int](($NextButton[1] + $NextButton[3] / 2.0) * ($clientH / $DesignSize[1]))
    $lparam = [IntPtr](($cy -shl 16) -bor ($cx -band 0xFFFF))
    [void][WpWin]::SendMessage($hwnd, 0x0200, [IntPtr]::Zero, $lparam)
    Start-Sleep -Milliseconds 120
    Send-Mouse -Hwnd $hwnd -X $cx -Y $cy -Msg 0x0201   # down
    Start-Sleep -Milliseconds $HoldMs
    Send-Mouse -Hwnd $hwnd -X $cx -Y $cy -Msg 0x0202   # up
} else {
    Write-Host 'no-hold run'
}
Start-Sleep -Milliseconds 3000

Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 600

Write-Host ''
Write-Host "--- log: seek/speed/reopen/render ---"
Get-Content -LiteralPath $logPath |
    Select-String -Pattern 'Seek|seek|speed|swap|Opening audio|render started|idle|Playback:|open_entry|failed|warn|ERROR|pace|empty-buffer' |
    ForEach-Object { $_.Line }