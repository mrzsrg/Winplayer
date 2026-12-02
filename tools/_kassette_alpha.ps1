Add-Type -AssemblyName System.Drawing
$root = Join-Path (Split-Path -Parent $PSScriptRoot) 'assets\sprites\kassettes'
foreach ($dir in (Get-ChildItem -Path $root -Directory | Sort-Object Name)) {
  $shell = Get-ChildItem -Path $dir.FullName -Filter 'kassette_*.png' | Select-Object -First 1
  if (-not $shell) { continue }
  $b = [System.Drawing.Bitmap]::FromFile($shell.FullName)
  $w = $b.Width; $h = $b.Height
  $tl = $b.GetPixel(0,0); $tr = $b.GetPixel($w-1,0); $bl = $b.GetPixel(0,$h-1); $br = $b.GetPixel($w-1,$h-1)
  $fx = -1; for ($x=0; $x -lt [Math]::Min($w,300); $x++) { if ($b.GetPixel($x,0).A -gt 0) { $fx = $x; break } }
  $fy = -1; for ($y=0; $y -lt [Math]::Min($h,300); $y++) { if ($b.GetPixel(0,$y).A -gt 0) { $fy = $y; break } }
  Write-Output ("{0,-12} {1}x{2}  TL A={3}  TR A={4}  BL A={5}  BR A={6}  firstX(y=0)={7} firstY(x=0)={8}" -f $dir.Name,$w,$h,$tl.A,$tr.A,$bl.A,$br.A,$fx,$fy)
  $b.Dispose()
}
