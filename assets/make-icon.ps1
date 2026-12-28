# Builds the Noesys app icon from ..\AppIcon.png: assets/noesys.ico (16-256 px, for
# Windows) and assets/noesys-256.png / src\webui\icon.png (web UI). The source art
# already has a transparent background; it is only cropped and centred, no plate.
Add-Type -AssemblyName System.Drawing

$p = Join-Path $PSScriptRoot '..\AppIcon.png'
$src = [System.Drawing.Bitmap]::FromFile((Resolve-Path $p))

# Tight bounding box of the visible art.
$minX = $src.Width; $minY = $src.Height; $maxX = 0; $maxY = 0
for ($y = 0; $y -lt $src.Height; $y += 4) {
    for ($x = 0; $x -lt $src.Width; $x += 4) {
        if ($src.GetPixel($x, $y).A -gt 16) {
            if ($x -lt $minX) { $minX = $x }
            if ($x -gt $maxX) { $maxX = $x }
            if ($y -lt $minY) { $minY = $y }
            if ($y -gt $maxY) { $maxY = $y }
        }
    }
}
if ($maxX -le $minX -or $maxY -le $minY) { throw 'AppIcon.png is empty' }
$crop = New-Object System.Drawing.Rectangle $minX, $minY, ($maxX - $minX + 1), ($maxY - $minY + 1)

$sizes = 16, 20, 24, 32, 40, 48, 64, 128, 256
$pngs = @()
foreach ($n in $sizes) {
    $bmp = New-Object System.Drawing.Bitmap $n, $n
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.PixelOffsetMode = 'HighQuality'
    $g.CompositingMode = 'SourceOver'
    $g.Clear([System.Drawing.Color]::Transparent)

    # Fit the art, aspect intact, into the canvas with a hair of padding.
    $box = $n * 0.94
    $scale = [Math]::Min($box / $crop.Width, $box / $crop.Height)
    $w = $crop.Width * $scale; $h = $crop.Height * $scale
    $dx = ($n - $w) / 2; $dy = ($n - $h) / 2
    $dest = New-Object System.Drawing.RectangleF $dx, $dy, $w, $h
    $g.DrawImage($src, $dest, $crop, [System.Drawing.GraphicsUnit]::Pixel)
    $g.Dispose()

    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $pngs += , $ms.ToArray()
    if ($n -eq 256) {
        $bmp.Save((Join-Path $PSScriptRoot 'noesys-256.png'), [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Save((Join-Path $PSScriptRoot '..\src\webui\icon.png'), [System.Drawing.Imaging.ImageFormat]::Png)
    }
    $bmp.Dispose()
}
$src.Dispose()

# ICO container with PNG-compressed images.
$out = New-Object System.IO.MemoryStream
$w = New-Object System.IO.BinaryWriter $out
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $n = $sizes[$i]; $len = $pngs[$i].Length
    $w.Write([byte]($n % 256)); $w.Write([byte]($n % 256)); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]$len); $w.Write([uint32]$offset)
    $offset += $len
}
foreach ($q in $pngs) { $w.Write($q) }
$w.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $PSScriptRoot 'noesys.ico'), $out.ToArray())
"wrote noesys.ico, noesys-256.png and src\webui\icon.png"
