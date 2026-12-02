Add-Type -AssemblyName System.Drawing
$assets = Join-Path (Split-Path -Parent $PSScriptRoot) 'assets\sprites'
$files = @((Join-Path $assets 'main_window\main_background.png'), (Join-Path $assets 'playlist\playlist_background.png'))
foreach ($f in $files) {
  $b = [System.Drawing.Bitmap]::FromFile($f)
  $w = $b.Width; $h = $b.Height
  Write-Output ("== {0} {1}x{2}" -f (Split-Path $f -Leaf),$w,$h)
  $rows = foreach ($y in @(0,1,2,3,4,6,8,10,12,16,20,24,30,40)) { $x = -1; for ($i=0; $i -lt 120; $i++) { if ($b.GetPixel($i,$y).A -gt 0) { $x = $i; break } }; "y=$y firstX=$x" }
  Write-Output ('  TL rows: ' + ($rows -join '  '))
  $cols = foreach ($x in @(0,1,2,3,4,6,8,10,12,16,20,24,30,40)) { $y = -1; for ($i=0; $i -lt 120; $i++) { if ($b.GetPixel($x,$i).A -gt 0) { $y = $i; break } }; "x=$x firstY=$y" }
  Write-Output ('  TL cols: ' + ($cols -join '  '))
  $semi = 0; $tot = 0
  for ($y=0; $y -lt $h; $y += 1) { for ($x=0; $x -lt 24; $x++) { $a = $b.GetPixel($x,$y).A; $tot++; if ($a -gt 0 -and $a -lt 255) { $semi++ } } }
  Write-Output ("  left band 24px: semi={0} of {1}" -f $semi,$tot)
  $semi = 0; $tot = 0
  for ($x=0; $x -lt $w; $x += 1) { for ($y=0; $y -lt 24; $y++) { $a = $b.GetPixel($x,$y).A; $tot++; if ($a -gt 0 -and $a -lt 255) { $semi++ } } }
  Write-Output ("  top band 24px: semi={0} of {1}" -f $semi,$tot)
  $b.Dispose()
}
