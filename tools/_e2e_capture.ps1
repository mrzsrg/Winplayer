# E2E: shared mode + запись лупбэка: игра 3с, hold Next 3с, отпускание 3с.
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\winplayer.exe'),
    [string]$FFMPEG = 'ffmpeg'
)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public struct RECT { public int left; public int top; public int right; public int bottom; }
public static class WpWin2 {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(IntPtr c, string t);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    [DllImport("user32.dll")] public static extern bool SetThreadDpiAwarenessContext(IntPtr v);
}
'@
[void][WpWin2]::SetProcessDpiAwarenessContext([IntPtr]-4)
[void][WpWin2]::SetThreadDpiAwarenessContext([IntPtr]-4)
$Power = @(49.0, 50.0, 130.0, 48.0); $Play = @(2270.0, 909.0, 131.0, 131.0); $Next = @(2505.0, 909.0, 131.0, 131.0)
$Design = @(3007.0, 1189.0)
function Click-Rect($h, $r, $cw, $ch) {
    $x = [int](($r[0] + $r[2]/2.0) * ($cw / $Design[0])); $y = [int](($r[1] + $r[3]/2.0) * ($ch / $Design[1]))
    [void][WpWin2]::SendMessage($h, 0x0200, [IntPtr]::Zero, [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)))
    Start-Sleep -Milliseconds 120
    [void][WpWin2]::SendMessage($h, 0x0201, [IntPtr]1, [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)))
    Start-Sleep -Milliseconds 80
    [void][WpWin2]::SendMessage($h, 0x0202, [IntPtr]1, [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)))
}
Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
$env:WINPLAYER_OUTPUT = 'shared'
$env:RUST_LOG = 'wp=debug,wp_audio=debug,winplayer=info'
$logPath = Join-Path (Split-Path $Exe) 'winplayer.log'
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }
$p = Start-Process -FilePath $Exe -WorkingDirectory (Split-Path $Exe) -PassThru
$h = [IntPtr]::Zero
for ($i=0; $i -lt 100 -and $h -eq [IntPtr]::Zero; $i++) { $h = [WpWin2]::FindWindow([IntPtr]::Zero, 'WINPLAYER'); if ($h -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 } }
if ($h -eq [IntPtr]::Zero) { throw 'no window' }
$deadline = (Get-Date).AddSeconds(60)
while ((Get-Date) -lt $deadline) { if ((Select-String -Path $logPath -Pattern 'renderer ready' -ErrorAction SilentlyContinue)) { break }; Start-Sleep -Milliseconds 250 }
Start-Sleep -Milliseconds 800
$r = New-Object RECT; [void][WpWin2]::GetClientRect($h, [ref]$r)
$sx = 1.0; $sy = 1.0
$m = Select-String -Path $logPath -Pattern 'surface=(\d+)x(\d+)' | Select-Object -First 1
if ($m) { $sx = [int]$m.Matches[0].Groups[1].Value / ($r.right - $r.left); $sy = [int]$m.Matches[0].Groups[2].Value / ($r.bottom - $r.top) }
$cw = [int](($r.right - $r.left) * $sx); $ch = [int](($r.bottom - $r.top) * $sy)
[void][WpWin2]::SetForegroundWindow($h)
Click-Rect $h $Power $cw $ch
$dl = (Get-Date).AddSeconds(8)
while ((Get-Date) -lt $dl) { if ((Select-String -Path $logPath -Pattern 'Power: on')) { break }; Start-Sleep -Milliseconds 200 }
Start-Sleep -Milliseconds 1000
Click-Rect $h $Play $cw $ch
$dl = (Get-Date).AddSeconds(8)
while ((Get-Date) -lt $dl) { if ((Select-String -Path $logPath -Pattern 'Playback: playing')) { break }; Start-Sleep -Milliseconds 200 }
Write-Host 'playing; capture start'
$cap = Join-Path $PSScriptRoot '_tmp\cap_shared.wav'
$capProc = Start-Process -FilePath $FFMPEG -ArgumentList @('-y','-f','dshow','-i','audio=virtual-audio-capturer','-t','12','-ac','2','-ar','48000',$cap) -PassThru -WindowStyle Hidden
Start-Sleep -Milliseconds 3000
Write-Host 'hold next'
$x = [int](($Next[0] + $Next[2]/2.0) * ($cw / $Design[0])); $y = [int](($Next[1] + $Next[3]/2.0) * ($ch / $Design[1]))
[void][WpWin2]::SendMessage($h, 0x0200, [IntPtr]::Zero, [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)))
Start-Sleep -Milliseconds 120
[void][WpWin2]::SendMessage($h, 0x0201, [IntPtr]1, [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)))
Start-Sleep -Milliseconds 3000
[void][WpWin2]::SendMessage($h, 0x0202, [IntPtr]1, [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)))
Write-Host 'released; wait capture end'
Start-Sleep -Milliseconds 7000
$capProc | Wait-Process -Timeout 20 -ErrorAction SilentlyContinue
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 500
Write-Host '--- log seek/speed ---'
Get-Content -LiteralPath $logPath | Select-String -Pattern 'Seek|speed|swap|seek failed|Playback:|pace|empty-buffer' | ForEach-Object { $_.Line } | Select-Object -Last 40
