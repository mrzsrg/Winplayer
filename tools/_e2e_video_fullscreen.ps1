# End-to-end проверка полноэкранного видео без участия человека.
#
# Запускает winplayer.exe с MP4, программно нажимает питание и Play, дважды
# кликает по видеополю и проверяет, что открылось окно «WINPLAYER VIDEO».
# Затем жмёт play/pause, перематывает на середину, меняет громкость, закрывает
# окно по Esc и повторно — двойным кликом. Скриншоты оверлея складываются в
# target\video_fullscreen_*.png.
#
# Почему SendMessage, а не PostMessage: PostMessage только кладёт сообщение в
# очередь, и в тесте без активного окна клик может не дойти до обработчика;
# SendMessage вызывает оконную процедуру синхронно, поэтому клик не теряется.
# Координаты берутся из design-пространства wp-ui
# (главное окно 3007x1189, оверлей видео 2539x1573) и масштабируются в
# физические клиентские пиксели окна.

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\debug\winplayer.exe'),
    [string]$Track = (Join-Path $PSScriptRoot '..\83d56827-28f1-4c0f-913f-6a45a66d850c.MP4'),
    [int]$ReadyTimeoutSec = 45,
    [int]$PowerWaitMs = 2600,
    [int]$PlayWaitMs = 3200,
    [switch]$KeepRunning
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public struct RECT { public int left; public int top; public int right; public int bottom; }

public struct CURSORINFO { public int cbSize; public int flags; public IntPtr hCursor; public int x; public int y; }

public static class WpWin {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(IntPtr cls, string title);

    [DllImport("user32.dll")]
    public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);

    [DllImport("user32.dll")]
    public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);

    [DllImport("user32.dll")]
    public static extern bool GetCursorInfo(ref CURSORINFO info);

    [DllImport("user32.dll")]
    public static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);

    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    public static extern bool SetProcessDpiAwarenessContext(IntPtr value);

    [DllImport("user32.dll")]
    public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
}
'@

# Без этого на 150 % DPI клиентские размеры приходят виртуализированными
# (752x297 вместо 1128x446), и клики бьют мимо кнопок.
[void][WpWin]::SetProcessDpiAwarenessContext([IntPtr]-4)
[void][WpWin]::SetThreadDpiAwarenessContext([IntPtr]-4)

$MainDesign = @(3007.0, 1189.0)
$VideoDesign = @(2539.0, 1573.0)
$PowerButton = @(49.0, 50.0, 130.0, 48.0)
$PlayButton = @(2270.0, 909.0, 131.0, 131.0)
$VideoField = @(1668.0, 180.0, 1212.0, 564.0)

# Прямоугольники оверлея в design-пространстве video_control.psd.
$VideoPlay = @(1260.0, 1465.0, 29.0, 31.0)
$VideoSeek = @(137.0, 1389.0, 2267.0, 8.0)
$VideoVolume = @(1972.0, 1477.0, 229.0, 8.0)

function Send-Move {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y)
    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    [void][WpWin]::SendMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)  # WM_MOUSEMOVE
}

function Send-Click {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y)

    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    [void][WpWin]::SendMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)  # WM_MOUSEMOVE
    Start-Sleep -Milliseconds 60
    [void][WpWin]::SendMessage($Hwnd, 0x0201, [IntPtr]1, $lparam)       # WM_LBUTTONDOWN
    Start-Sleep -Milliseconds 60
    [void][WpWin]::SendMessage($Hwnd, 0x0202, [IntPtr]0, $lparam)       # WM_LBUTTONUP
}

function Click-DesignRect {
    param([IntPtr]$Hwnd, [double[]]$Rect, [double[]]$Design, [int]$Width, [int]$Height)

    $cx = [int](($Rect[0] + $Rect[2] / 2.0) * ($Width / $Design[0]))
    $cy = [int](($Rect[1] + $Rect[3] / 2.0) * ($Height / $Design[1]))
    Send-Click -Hwnd $Hwnd -X $cx -Y $cy
}

function Save-WindowShot {
    param([IntPtr]$Hwnd, [string]$Path)

    $rect = New-Object RECT
    [void][WpWin]::GetWindowRect($Hwnd, [ref]$rect)
    $w = $rect.right - $rect.left
    $h = $rect.bottom - $rect.top
    if ($w -le 0 -or $h -le 0) { throw "bad window rect ${w}x${h}" }
    Add-Type -AssemblyName System.Drawing
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($rect.left, $rect.top, 0, 0, (New-Object System.Drawing.Size $w, $h))
    $g.Dispose()
    $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

function Wait-LogPattern {
    param([string]$Path, [string]$Pattern, [int]$TimeoutSec)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if (Test-Path $Path) {
            $m = Select-String -Path $Path -Pattern $Pattern -ErrorAction SilentlyContinue | Select-Object -Last 1
            if ($m) { return $m.Line }
        }
        Start-Sleep -Milliseconds 250
    }
    return $null
}

function Count-LogPattern {
    param([string]$Path, [string]$Pattern)
    if (-not (Test-Path $Path)) { return 0 }
    return @(Select-String -Path $Path -Pattern $Pattern -ErrorAction SilentlyContinue).Count
}

# Виден ли курсор сейчас (флаг CURSOR_SHOWING из GetCursorInfo). Полноэкранное
# окно прячет его только в нижней зоне, поэтому по этому флагу и проверяем,
# что над остальным кадром указатель не исчезает.
function Test-CursorShown {
    $info = New-Object CURSORINFO
    $info.cbSize = [System.Runtime.InteropServices.Marshal]::SizeOf([type][CURSORINFO])
    if (-not [WpWin]::GetCursorInfo([ref]$info)) { return $null }
    return [bool]($info.flags -band 0x1)
}

function Fail-Test {
    param([string]$Message)
    Write-Host "RESULT: FAIL ($Message)"
    if (-not $KeepRunning) {
        Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    }
    exit 1
}

# Физический клиентский размер главного окна. На DPI-виртуализированном
# процессе GetClientRect отдаёт логические пиксели, а приложение пишет в лог
# фактический размер поверхности — по нему и считаем коэффициент.
function Get-PhysicalMainSize {
    param([IntPtr]$Hwnd, [string]$LogPath)

    $rect = New-Object RECT
    [void][WpWin]::GetClientRect($Hwnd, [ref]$rect)
    $rawW = $rect.right - $rect.left
    $rawH = $rect.bottom - $rect.top
    $scaleX = 1.0
    $scaleY = 1.0
    if (Test-Path $LogPath) {
        $line = Select-String -Path $LogPath -Pattern 'renderer ready:.*surface=(\d+)x(\d+)' |
            Select-Object -First 1
        if ($line -and $line.Matches.Count -gt 0) {
            $physW = [int]$line.Matches[0].Groups[1].Value
            $physH = [int]$line.Matches[0].Groups[2].Value
            if ($rawW -gt 0) { $scaleX = $physW / $rawW }
            if ($rawH -gt 0) { $scaleY = $physH / $rawH }
        }
    }
    return @([int]($rawW * $scaleX), [int]($rawH * $scaleY), $scaleX, $scaleY)
}

$Exe = (Resolve-Path $Exe).Path
$Track = (Resolve-Path $Track).Path
$logPath = Join-Path (Split-Path $Exe) 'winplayer.log'
$outDir = Join-Path (Split-Path $Exe) '..\..\target'
if (-not (Test-Path $outDir)) { $outDir = Split-Path $Exe }

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }

$env:RUST_LOG = 'wp=debug,wp_audio=debug,winplayer=info'
Write-Host "launch: $Exe"
Write-Host "video : $Track"
$process = Start-Process -FilePath $Exe -ArgumentList "`"$Track`"" -WorkingDirectory (Split-Path $Exe) -PassThru

$hwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 100 -and $hwnd -eq [IntPtr]::Zero; $i++) {
    $hwnd = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER')
    if ($hwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200 }
}
if ($hwnd -eq [IntPtr]::Zero) {
    Fail-Test 'main window WINPLAYER not found'
}
if (-not (Wait-LogPattern -Path $logPath -Pattern 'WINPLAYER ready' -TimeoutSec $ReadyTimeoutSec)) {
    Fail-Test 'main renderer did not become ready'
}
Start-Sleep -Milliseconds 800

$mainSize = Get-PhysicalMainSize -Hwnd $hwnd -LogPath $logPath
$cw = $mainSize[0]
$ch = $mainSize[1]
$scaleX = $mainSize[2]
$scaleY = $mainSize[3]
Write-Host "main client ${cw}x${ch} (scale ${scaleX}x${scaleY})"
[void][WpWin]::SetForegroundWindow($hwnd)
Start-Sleep -Milliseconds 250

Write-Host 'power on'
Click-DesignRect -Hwnd $hwnd -Rect $PowerButton -Design $MainDesign -Width $cw -Height $ch
if (-not (Wait-LogPattern -Path $logPath -Pattern 'Power: on' -TimeoutSec 6)) {
    Fail-Test 'power did not turn on'
}
Start-Sleep -Milliseconds $PowerWaitMs

Write-Host 'play'
Click-DesignRect -Hwnd $hwnd -Rect $PlayButton -Design $MainDesign -Width $cw -Height $ch
if (-not (Wait-LogPattern -Path $logPath -Pattern 'Playback: playing' -TimeoutSec 8)) {
    Fail-Test 'playback did not start'
}
Start-Sleep -Milliseconds $PlayWaitMs

Write-Host 'double-click video field'
$vx = [int](($VideoField[0] + $VideoField[2] / 2.0) * ($cw / $MainDesign[0]))
$vy = [int](($VideoField[1] + $VideoField[3] / 2.0) * ($ch / $MainDesign[1]))
Send-Click -Hwnd $hwnd -X $vx -Y $vy
Start-Sleep -Milliseconds 100
Send-Click -Hwnd $hwnd -X $vx -Y $vy
Start-Sleep -Milliseconds 1600

$full = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER VIDEO')
if ($full -eq [IntPtr]::Zero) {
    Fail-Test 'fullscreen window not found'
}
Write-Host "fullscreen window: $full"
[void][WpWin]::SetForegroundWindow($full)
Start-Sleep -Milliseconds 400

$fr = New-Object RECT
[void][WpWin]::GetClientRect($full, [ref]$fr)
$fw = [int](($fr.right - $fr.left) * $scaleX)
$fh = [int](($fr.bottom - $fr.top) * $scaleY)
Write-Host "fullscreen client ${fw}x${fh}"

$sx = $fw / $VideoDesign[0]
$sy = $fh / $VideoDesign[1]
$playX = [int](($VideoPlay[0] + $VideoPlay[2] / 2.0) * $sx)
$playY = [int](($VideoPlay[1] + $VideoPlay[3] / 2.0) * $sy)
$seekX = [int](($VideoSeek[0] + $VideoSeek[2] * 0.5) * $sx)
$seekY = [int](($VideoSeek[1] + $VideoSeek[3] / 2.0) * $sy)
$volX = [int](($VideoVolume[0] + $VideoVolume[2] * 0.30) * $sx)
$volY = [int](($VideoVolume[1] + $VideoVolume[3] / 2.0) * $sy)

# Управление всплывает от движения в нижнюю зону. Ведём курсор в левый
# нижний угол, где нет кнопок, иначе сам «показ» оверлея нажмёт play.
Send-Move -Hwnd $full -X 12 -Y ($fh - 12)
Start-Sleep -Milliseconds 300
Save-WindowShot -Hwnd $full -Path (Join-Path $outDir 'video_fullscreen_controls.png')
$cursorInZone = Test-CursorShown
Write-Host "  cursor shown in zone -> $cursorInZone"

# Управление прячется через 1,5 с (плюс 0,18 с затухания), и вместе с ним
# курсор — но только потому, что он остался в нижней зоне.
Start-Sleep -Milliseconds 2200
Save-WindowShot -Hwnd $full -Path (Join-Path $outDir 'video_fullscreen_hidden.png')
# Окно прячет курсор, только пока указатель над ним (winit делает то же самое),
# поэтому во время прогона настоящую мышь лучше не двигать.
$cursorHidden = Test-CursorShown
Write-Host "  cursor shown after hide -> $cursorHidden"

# Курсор вне зоны всплытия: управление остаётся скрытым, а указатель должен
# быть видимым — иначе он «теряется» над кадром.
Send-Move -Hwnd $full -X ([int]($fw * 0.5)) -Y ([int]($fh * 0.2))
Start-Sleep -Milliseconds 400
$cursorAway = Test-CursorShown
Write-Host "  cursor shown outside zone -> $cursorAway"

# Пауза без движения гасит курсор в любой точке кадра, не только в нижней зоне.
Start-Sleep -Milliseconds 2200
$cursorAwayHidden = Test-CursorShown
Write-Host "  cursor shown outside zone after pause -> $cursorAwayHidden"

Write-Host 'pause'
Send-Click -Hwnd $full -X $playX -Y $playY
Start-Sleep -Milliseconds 600
$paused = Count-LogPattern -Path $logPath -Pattern 'Playback: paused'
Write-Host "  Playback: paused -> $paused"

Write-Host 'resume'
Send-Click -Hwnd $full -X $playX -Y $playY
Start-Sleep -Milliseconds 600
$playing = Count-LogPattern -Path $logPath -Pattern 'Playback: playing'
Write-Host "  Playback: playing -> $playing"

Write-Host 'seek 50%'
Send-Click -Hwnd $full -X $seekX -Y $seekY
Start-Sleep -Milliseconds 900
$seek = Count-LogPattern -Path $logPath -Pattern 'Seek:'
Write-Host "  Seek -> $seek"
Save-WindowShot -Hwnd $full -Path (Join-Path $outDir 'video_fullscreen_seek.png')

Write-Host 'volume 30%'
Send-Click -Hwnd $full -X $volX -Y $volY
Start-Sleep -Milliseconds 600
Save-WindowShot -Hwnd $full -Path (Join-Path $outDir 'video_fullscreen_volume.png')

Write-Host 'escape'
[void][WpWin]::SendMessage($full, 0x0100, [IntPtr]0x1B, [IntPtr]0)
Start-Sleep -Milliseconds 500
$afterEsc = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER VIDEO')
Write-Host "  fullscreen after Esc: $afterEsc"

Write-Host 'reopen and close by double click'
Send-Click -Hwnd $hwnd -X $vx -Y $vy
Start-Sleep -Milliseconds 100
Send-Click -Hwnd $hwnd -X $vx -Y $vy
Start-Sleep -Milliseconds 1400
$full2 = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER VIDEO')
Write-Host "  reopened: $full2"
$afterDouble = [IntPtr]::Zero
if ($full2 -ne [IntPtr]::Zero) {
    Send-Click -Hwnd $full2 -X ([int]($fw * 0.5)) -Y ([int]($fh * 0.5))
    Start-Sleep -Milliseconds 100
    Send-Click -Hwnd $full2 -X ([int]($fw * 0.5)) -Y ([int]($fh * 0.5))
    Start-Sleep -Milliseconds 600
    $afterDouble = [WpWin]::FindWindow([IntPtr]::Zero, 'WINPLAYER VIDEO')
}
Write-Host "  fullscreen after double click: $afterDouble"

if (-not $KeepRunning) {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500
}

$opened = Count-LogPattern -Path $logPath -Pattern 'video: fullscreen opened'
$closed = Count-LogPattern -Path $logPath -Pattern 'video: fullscreen closed'
Write-Host ''
Write-Host "summary: opened=$opened closed=$closed paused=$paused playing=$playing seek=$seek"
Write-Host "cursor: in_zone=$cursorInZone hidden_after_hide=$cursorHidden outside_zone=$cursorAway away_hidden=$cursorAwayHidden"
if ($opened -ge 1 -and $closed -ge 2 -and $paused -ge 1 -and $playing -ge 1 -and $seek -ge 1 -and
    $cursorInZone -eq $true -and $cursorHidden -eq $false -and $cursorAway -eq $true -and
    $cursorAwayHidden -eq $false -and
    $afterEsc -eq [IntPtr]::Zero -and $afterDouble -eq [IntPtr]::Zero) {
    Write-Host 'RESULT: OK'
    exit 0
} else {
    Write-Host 'RESULT: FAIL'
    exit 1
}
