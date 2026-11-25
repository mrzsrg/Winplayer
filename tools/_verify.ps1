param([string]$Color = '#000000', [string]$Tag = 'x')
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class W5 {
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
}
public struct RECT { public int Left, Top, Right, Bottom; }
"@
$back = Start-Process -FilePath 'pwsh.exe' -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','C:\Users\2007f\Desktop\дубль\winplayer\tools\_backdrop.ps1','-TopMost','-Color',$Color -PassThru
Start-Sleep -Seconds 4
$p = Start-Process -FilePath 'C:\Users\2007f\Desktop\дубль\winplayer\target\release\winplayer.exe' -PassThru
Start-Sleep -Seconds 10
$p.Refresh()
$hwnd = $p.MainWindowHandle
[W5]::SetWindowPos($hwnd, [IntPtr](-1), 0, 0, 0, 0, 0x0001 -bor 0x0002 -bor 0x0010) | Out-Null
Start-Sleep -Milliseconds 1500
$file = Join-Path $env:TEMP "_ver_${Tag}.png"
& 'C:\Users\2007f\Desktop\дубль\winplayer\tools\_screenshot.ps1' -Out $file | Out-Null
$b = [System.Drawing.Bitmap]::FromFile($file)
$wr = New-Object RECT
[W5]::GetWindowRect($hwnd, [ref]$wr) | Out-Null
$ww = $wr.Right - $wr.Left; $hh = $wr.Bottom - $wr.Top
Write-Output ("main rect: {0},{1}..{2},{3}  size {4}x{5}" -f $wr.Left,$wr.Top,$wr.Right,$wr.Bottom,$ww,$hh)
$cx = $wr.Left + [int]($ww / 2); $cy = $wr.Top + [int]($hh / 2)
$lx = $wr.Left + 3; $rx = $wr.Right - 4
$ty = $wr.Top + 3; $by = $wr.Bottom - 4
$pts = @( @($rx,$cy,'right'), @($lx,$cy,'left'), @($cx,$ty,'top'), @($cx,$by,'bottom'), @($lx,$ty,'TL'), @($rx,$ty,'TR'), @($lx,$by,'BL'), @($rx,$by,'BR'), @($cx,$cy,'center') )
$parts = foreach ($q in $pts) { $c = $b.GetPixel($q[0],$q[1]); "$($q[2])=$($c.R),$($c.G),$($c.B)" }
Write-Output ("[{0}] {1}" -f $Tag, ($parts -join '  '))
$diag = foreach ($i in @(0,1,2,3,4,6,8,12)) { $c = $b.GetPixel(($wr.Left + 2 + $i), ($wr.Top + 2 + $i)); "d$i=$($c.R),$($c.G),$($c.B)" }
Write-Output ("[{0}] TL diag {1}" -f $Tag, ($diag -join ' '))
$b.Dispose()
Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue

Stop-Process -Id $p.Id -Force
Stop-Process -Id $back.Id -Force
