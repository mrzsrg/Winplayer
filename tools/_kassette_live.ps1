param([string]$Color = '#000000', [string]$Tag = 'k')
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class W6 {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
    public static IntPtr Find(uint pid, string prefix) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p != pid) return true;
            var sb = new StringBuilder(512);
            GetWindowText(h, sb, 512);
            if (sb.ToString().StartsWith(prefix)) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static void Click(int x, int y) {
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(120);
        mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(60);
        mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero);
    }
}
public struct RECT { public int Left, Top, Right, Bottom; }
"@
$root = 'C:\Users\2007f\Desktop\дубль\winplayer'
$back = Start-Process -FilePath 'pwsh.exe' -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File',"$root\tools\_backdrop.ps1",'-TopMost','-Color',$Color -PassThru
Start-Sleep -Seconds 4
$p = Start-Process -FilePath "$root\target\release\winplayer.exe" -PassThru
Start-Sleep -Seconds 11
$p.Refresh()
$main = $p.MainWindowHandle
[W6]::SetWindowPos($main, [IntPtr](-1), 0, 0, 0, 0, 0x0001 -bor 0x0002 -bor 0x0010) | Out-Null
Start-Sleep -Milliseconds 1200
$mr = New-Object RECT
[W6]::GetWindowRect($main, [ref]$mr) | Out-Null
Write-Output ("main rect: {0},{1}..{2},{3}" -f $mr.Left,$mr.Top,$mr.Right,$mr.Bottom)
$w = $mr.Right - $mr.Left; $h = $mr.Bottom - $mr.Top
$L = [int]$mr.Left
$T = [int]$mr.Top
$ww = [int]$mr.Right - $L
$hh = [int]$mr.Bottom - $T
# rect кнопок задан в дизайн-пространстве 3007x1189; окно = design / 4 * scale.
$kx = $L + [int]((103.0 + 25.0) * $ww / 3007.0) + 1
$kyTop = $T + [int]((1033.0 + 25.0) * $hh / 1189.0) + 1
$kyBot = $T + [int]((1189.0 - 1033.0 - 25.0) * $hh / 1189.0) + 1
Write-Output ("click candidates: {0},{1}  and {0},{2}" -f $kx, $kyTop, $kyBot)
$cands = @()
$cands += ,@($kx, $kyTop)
$cands += ,@($kx, $kyBot)
$opened = $false
foreach ($c in $cands) {
  Write-Output ("click {0},{1}" -f $c[0],$c[1])
  [W6]::Click($c[0], $c[1])
  Start-Sleep -Seconds 3
  $k = [W6]::Find([uint32]$p.Id, 'WINPLAYER CASSETTE')
  $log = Get-Content -LiteralPath "$root\winplayer.log" -Raw -ErrorAction SilentlyContinue
  if ($k -ne [IntPtr]::Zero -or ($log -match 'CASSETTE')) { Write-Output 'kassette window detected'; $opened = $true; break }
}
if (-not $opened) { Write-Output 'kassette NOT opened'; Stop-Process -Id $p.Id -Force; Stop-Process -Id $back.Id -Force; exit 1 }
$k = [W6]::Find([uint32]$p.Id, 'WINPLAYER CASSETTE')
if ($k -ne [IntPtr]::Zero) {
  [W6]::SetWindowPos($k, [IntPtr](-1), 0, 0, 0, 0, 0x0001 -bor 0x0002 -bor 0x0010) | Out-Null
  Start-Sleep -Seconds 2
  $kr = New-Object RECT
  [W6]::GetWindowRect($k, [ref]$kr) | Out-Null
  Write-Output ("kassette rect: {0},{1}..{2},{3}  size {4}x{5}" -f $kr.Left,$kr.Top,$kr.Right,$kr.Bottom,($kr.Right-$kr.Left),($kr.Bottom-$kr.Top))
  $file = Join-Path $env:TEMP "_kass_${Tag}.png"
  & "$root\tools\_screenshot.ps1" -Out $file | Out-Null
  $b = [System.Drawing.Bitmap]::FromFile($file)
  $cx = [int](($kr.Left + $kr.Right) / 2); $cy = [int](($kr.Top + $kr.Bottom) / 2)
  $kx1 = $kr.Left + 2; $kx2 = $kr.Right - 3
  $ky1 = $kr.Top + 2;  $ky2 = $kr.Bottom - 3
  $kx3 = $kr.Left + 3; $kx4 = $kr.Right - 4
  $ky3 = $kr.Top + 3
  $pts = @(
    @($kx1, $cy, 'L+2'),
    @($kx2, $cy, 'R-3'),
    @($cx, $ky1, 'T+2'),
    @($cx, $ky2, 'B-3'),
    @($kx3, $ky3, 'TL'),
    @($kx4, $ky3, 'TR'),
    @($cx, $cy, 'C')
  )
  $parts = foreach ($q in $pts) { $c = $b.GetPixel($q[0],$q[1]); "$($q[2])=$($c.R),$($c.G),$($c.B)" }
  Write-Output ("[{0}] {1}" -f $Tag, ($parts -join '  '))
  $b.Dispose()
  Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue

} else { Write-Output 'kassette hwnd not found' }
Stop-Process -Id $p.Id -Force
Stop-Process -Id $back.Id -Force
