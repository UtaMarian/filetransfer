# Draws the application icon (two arrows on a blue tile) and writes app.ico next to this script.
Add-Type -AssemblyName System.Drawing
$pngs = foreach ($s in 16, 24, 32, 48, 64, 256) {
    $bmp = New-Object Drawing.Bitmap $s, $s
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $r = [single]($s * 0.22); $d = 2 * $r; $e = $s - $d
    $tile = New-Object Drawing.Drawing2D.GraphicsPath
    $tile.AddArc(0, 0, $d, $d, 180, 90); $tile.AddArc($e, 0, $d, $d, 270, 90)
    $tile.AddArc($e, $e, $d, $d, 0, 90); $tile.AddArc(0, $e, $d, $d, 90, 90); $tile.CloseFigure()
    $g.FillPath((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(37, 99, 235))), $tile)
    foreach ($flip in $false, $true) {
        $pts = foreach ($p in @(.20,.30), @(.56,.30), @(.56,.18), @(.82,.37), @(.56,.56), @(.56,.44), @(.20,.44)) {
            $x = $p[0]; $y = $p[1]
            if ($flip) { $x = 1 - $x; $y = 1 - $y }
            New-Object Drawing.PointF ([single]($x * $s)), ([single]($y * $s))
        }
        $alpha = if ($flip) { 190 } else { 255 }
        $g.FillPolygon((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb($alpha, 255, 255, 255))), [Drawing.PointF[]]$pts)
    }
    $ms = New-Object IO.MemoryStream
    $bmp.Save($ms, [Drawing.Imaging.ImageFormat]::Png)
    , @($s, $ms.ToArray())
}
$out = New-Object IO.MemoryStream; $w = New-Object IO.BinaryWriter $out
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$pngs.Count)
$offset = 6 + 16 * $pngs.Count
foreach ($p in $pngs) {
    $b = [byte]($p[0] % 256)
    $w.Write($b); $w.Write($b); $w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$p[1].Length); $w.Write([uint32]$offset); $offset += $p[1].Length
}
foreach ($p in $pngs) { $w.Write([byte[]]$p[1]) }
[IO.File]::WriteAllBytes("$PSScriptRoot\app.ico", $out.ToArray())
[IO.File]::WriteAllBytes("$PSScriptRoot\app.png", $pngs[5][1])
