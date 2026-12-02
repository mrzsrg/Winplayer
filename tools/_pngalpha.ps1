Add-Type -AssemblyName System.Drawing
$assets = Join-Path (Split-Path -Parent $PSScriptRoot) 'assets\sprites'
$files = @((Join-Path $assets 'main_window\main_background.png'), (Join-Path $assets 'playlist\playlist_background.png'))
foreach ($f in $files) {
  $b = [System.Drawing.Bitmap]::FromFile($f)
  Write-Output ("== {0}  {1}x{2}  fmt={3}" -f (Split-Path $f -Leaf), $b.Width, $b.Height, $b.PixelFormat)
  $w = $b.Width - 1; $h = $b.Height - 1
  $info = @(
    @(0,0,'TL'), @($w,0,'TR'), @(0,$h,'BL'), @($w,$h,'BR'),
    @([int]($w/2),0,'top-mid'), @([int]($w/2),$h,'bot-mid'), @(0,[int]($h/2),'left-mid'), @($w,[int]($h/2),'right-mid')
  )
  foreach ($p in $info) { $c = $b.GetPixel($p[0],$p[1]); Write-Output ("   {0,-9} ({1},{2}) A={3} RGB={4},{5},{6}" -f $p[2],$p[0],$p[1],$c.A,$c.R,$c.G,$c.B) }
  $diag = foreach ($i in @(0,1,2,3,4,5,6,8,10,12,16,20,24,32,40)) { $c = $b.GetPixel($i,$i); "$i:A=$($c.A)" }
  Write-Output ('   TL diag ' + ($diag -join ' '))
  $b.Dispose()
}
