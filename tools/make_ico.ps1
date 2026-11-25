# Собирает многоразмерный .ico из одного PNG — так готовится иконка
# `winplayer.exe` (файл `Winplayer.ico` в корне проекта).
#
# Windows сам масштабирует иконку, поэтому в .ico нужен набор размеров:
# 16/24/32/48 — проводник и панель задач, 64/128 — крупные значки,
# 256 — плитки и Alt+Tab на HiDPI. Каждый кадр сохраняется PNG-сжатым:
# формат Vista+ это поддерживает, файл получается заметно меньше BMP-кадров.
#
# Примеры:
#   pwsh tools/make_ico.ps1 -Source icon.png                  # -> icon.ico рядом
#   pwsh tools/make_ico.ps1 -Source icon.png -Destination Winplayer.ico
#   pwsh tools/make_ico.ps1 -Source icon.png -Sizes 16,32,48,256
#
# После замены Winplayer.ico достаточно пересобрать exe:
#   pwsh tools/make_dist.ps1 -ExeOnly
param(
    [Parameter(Mandatory = $true)][string]$Source,
    [string]$Destination = '',
    [int[]]$Sizes = @(16, 24, 32, 48, 64, 128, 256)
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$sourcePath = (Resolve-Path -LiteralPath $Source).Path
if (-not $Destination) {
    $Destination = Join-Path (Split-Path -Parent $sourcePath) `
        ([System.IO.Path]::GetFileNameWithoutExtension($sourcePath) + '.ico')
}

$sizes = @($Sizes | Sort-Object -Unique)
foreach ($size in $sizes) {
    if ($size -lt 1 -or $size -gt 256) {
        throw "размер иконки должен быть 1..256 px, а не $size"
    }
}

$image = [System.Drawing.Image]::FromFile($sourcePath)
try {
    $frames = @()
    foreach ($size in $sizes) {
        $bitmap = New-Object System.Drawing.Bitmap $size, $size
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        # Исходник растягивается на квадрат: под иконку лучше брать
        # квадратный PNG с прозрачным фоном, иначе картинка исказится.
        $graphics.DrawImage($image, 0, 0, $size, $size)
        $graphics.Dispose()
        $stream = New-Object System.IO.MemoryStream
        $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
        $frames += , $stream.ToArray()
        $stream.Dispose()
        $bitmap.Dispose()
    }
} finally {
    $image.Dispose()
}

$file = [System.IO.File]::Create($Destination)
$writer = New-Object System.IO.BinaryWriter $file
try {
    # ICONDIR: reserved=0, type=1 (иконка), число кадров.
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$frames.Count)
    # ICONDIRENTRY на кадр: размер в байте 0 значит 256 px.
    $offset = 6 + 16 * $frames.Count
    for ($index = 0; $index -lt $frames.Count; $index++) {
        $dimension = [byte]($sizes[$index] -band 0xFF)
        $writer.Write($dimension)     # width
        $writer.Write($dimension)     # height
        $writer.Write([byte]0)        # palette
        $writer.Write([byte]0)        # reserved
        $writer.Write([uint16]1)      # planes
        $writer.Write([uint16]32)     # bits per pixel
        $writer.Write([uint32]$frames[$index].Length)
        $writer.Write([uint32]$offset)
        $offset += $frames[$index].Length
    }
    foreach ($frame in $frames) {
        $writer.Write($frame)
    }
} finally {
    $writer.Dispose()
    $file.Dispose()
}

$bytes = (Get-Item -LiteralPath $Destination).Length
Write-Host ("готово: {0} (размеры {1} px, {2:N0} байт)" -f `
    $Destination, ($sizes -join '/'), $bytes)
