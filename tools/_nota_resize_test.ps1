param(
    [string]$Exe
)
if (-not $Exe) { $Exe = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\release\winplayer.exe' }

Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class N {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
    [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
}
"@
try { [N]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null } catch {}

$TOPMOST = [IntPtr](-1)
$SWP = 0x0001 -bor 0x0002 -bor 0x0040   # NOSIZE | NOMOVE | SHOWWINDOW
$LDOWN = 0x0002; $LUP = 0x0004; $RDOWN = 0x0008; $RUP = 0x0010

$script:targets = @{}
$script:wantPid = 0
$cb = [N+EnumProc]{
    param($h, $l)
    if (-not [N]::IsWindowVisible($h)) { return $true }
    $wpid = 0
    [N]::GetWindowThreadProcessId($h, [ref]$wpid) | Out-Null
    if ($wpid -ne $script:wantPid) { return $true }
    $sb = New-Object System.Text.StringBuilder 256
    [N]::GetWindowTextW($h, $sb, 256) | Out-Null
    $t = $sb.ToString()
    if ($t.StartsWith('WINPLAYER') -and -not $script:targets.ContainsKey($t)) { $script:targets[$t] = $h }
    return $true
}

function Find-Win([string]$prefix, [switch]$Exact) {
    $script:targets = @{}
    [N]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
    foreach ($k in $script:targets.Keys) {
        if ($Exact) { if ($k -eq $prefix) { return $script:targets[$k] } }
        elseif ($k.StartsWith($prefix)) { return $script:targets[$k] }
    }
    return [IntPtr]::Zero
}

function Size-Of([IntPtr]$h) {
    $r = New-Object N+RECT
    [N]::GetClientRect($h, [ref]$r) | Out-Null
    return @(($r.Right - $r.Left), ($r.Bottom - $r.Top))
}

function Center-Of([IntPtr]$h, [double]$fx, [double]$fy) {
    $r = New-Object N+RECT
    [N]::GetWindowRect($h, [ref]$r) | Out-Null
    $w = $r.Right - $r.Left
    $hh = $r.Bottom - $r.Top
    return @(($r.Left + [int]($w * $fx)), ($r.Top + [int]($hh * $fy)))
}

function Click([int[]]$pt, [uint32]$down, [uint32]$up) {
    [N]::SetCursorPos($pt[0], $pt[1]) | Out-Null
    Start-Sleep -Milliseconds 120
    [N]::mouse_event($down, 0, 0, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 80
    [N]::mouse_event($up, 0, 0, 0, [IntPtr]::Zero)
}

$proc = Start-Process -FilePath $Exe -PassThru
$script:wantPid = $proc.Id
Start-Sleep -Seconds 6
$main = Find-Win 'WINPLAYER' -Exact
if ($main -eq [IntPtr]::Zero) { 'main window not found'; Stop-Process -Id $proc.Id -Force; exit 1 }
[N]::SetWindowPos($main, $TOPMOST, 0, 0, 0, 0, $SWP) | Out-Null
[N]::SetForegroundWindow($main) | Out-Null
Start-Sleep -Milliseconds 500

# Кнопка KASSETTE главного окна: design (128, 1058) из полотна 3007x1189.
$mr = New-Object N+RECT
[N]::GetWindowRect($main, [ref]$mr) | Out-Null
"main window: outer=$($mr.Left),$($mr.Top)..$($mr.Right),$($mr.Bottom) alive=$(-not $proc.HasExited)"
Click (Center-Of $main (128.0 / 3007.0) (1058.0 / 1189.0)) $LDOWN $LUP
Start-Sleep -Seconds 3
$kassette = Find-Win 'WINPLAYER CASSETTE'
if ($kassette -eq [IntPtr]::Zero) {
    'kassette window not found; windows of pid:'
    $script:targets = @{}
    [N]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
    foreach ($k in $script:targets.Keys) { "  '$k' -> $($script:targets[$k].ToInt64())" }
    Stop-Process -Id $proc.Id -Force
    exit 1
}
[N]::SetWindowPos($kassette, $TOPMOST, 0, 0, 0, 0, $SWP) | Out-Null
Start-Sleep -Milliseconds 400

# Правый клик по кассете открывает «Ноту-202».
Click (Center-Of $kassette 0.5 0.5) $RDOWN $RUP
Start-Sleep -Seconds 2
$nota = Find-Win 'WINPLAYER NOTA-203'
if ($nota -eq [IntPtr]::Zero) { 'nota window not found'; Stop-Process -Id $proc.Id -Force; exit 1 }
[N]::SetWindowPos($nota, $TOPMOST, 0, 0, 0, 0, $SWP) | Out-Null
[N]::SetForegroundWindow($nota) | Out-Null
Start-Sleep -Milliseconds 600

$before = Size-Of $nota
$rect = New-Object N+RECT
[N]::GetWindowRect($nota, [ref]$rect) | Out-Null
"nota window: hwnd=$($nota.ToInt64()) outer=$($rect.Left),$($rect.Top) client=$($before[0])x$($before[1]) dpi=$([N]::GetDpiForWindow($nota))"

# Угол по кромке корпуса: 0.955 ширины полотна, 8 px от низа.
$w = $before[0]; $hh = $before[1]
$corner = @(($rect.Left + [int]($w * 2445.0 / 2564.0) - 5), ($rect.Top + $hh - 7))
$p = New-Object N+POINT
$p.X = $corner[0]; $p.Y = $corner[1]
$hit = [N]::WindowFromPoint($p)
$cls = New-Object System.Text.StringBuilder 256
[N]::GetClassNameW($hit, $cls, 256) | Out-Null
"corner probe {0},{1}: hwnd {2} class='{3}' {4}" -f $p.X, $p.Y, $hit.ToInt64(), $cls.ToString(), $(if ($hit -eq $nota) { 'HIT nota' } else { 'MISS' })

# Тянем угол на +120/+120 px.
[N]::SetCursorPos($corner[0], $corner[1]) | Out-Null
Start-Sleep -Milliseconds 150
[N]::mouse_event($LDOWN, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 120
for ($i = 1; $i -le 12; $i++) {
    [N]::SetCursorPos($corner[0] + $i * 10, $corner[1] + $i * 10) | Out-Null
    Start-Sleep -Milliseconds 60
}
[N]::mouse_event($LUP, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 800
$after = Size-Of $nota
"resize: before {0}x{1} -> after {2}x{3}" -f $before[0], $before[1], $after[0], $after[1]
if ($after[0] -gt $before[0] -and $after[1] -gt $before[1]) { 'RESIZE OK' } else { 'RESIZE FAILED' }

[N]::SetWindowPos($nota, [IntPtr](-2), 0, 0, 0, 0, $SWP) | Out-Null
Stop-Process -Id $proc.Id -Force
