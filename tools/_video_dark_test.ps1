# Временная проверка «тёмного экрана»: длинное видео → полный экран → выход →
# мини-режимы (кассета, «Нота») → возврат в главное окно. Скриншоты главного
# окна снимаются PrintWindow (фокус не нужен), видеополе измеряется по
# яркости/разбросу: живой кадр неоднороден, чёрная подложка — ровная.
#
# Запуск: pwsh -File tools/_video_dark_test.ps1

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\winplayer.exe'),
    [string]$Track = 'E:\Media\Терминатор 3 восстание машин 2003 4К UHD Лицензия.mp4',
    [int]$ReadyTimeoutSec = 60,
    [int]$OpenWaitMs = 4000,
    [switch]$WaitEnd
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;

public struct RECT { public int left; public int top; public int right; public int bottom; }

public delegate bool EnumProc(IntPtr hwnd, IntPtr lparam);

public static class WpWin {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(IntPtr cls, string title);

    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc proc, IntPtr lparam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr hwnd, StringBuilder text, int count);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);

    [DllImport("user32.dll")]
    public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);

    [DllImport("user32.dll")]
    public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);

    [DllImport("user32.dll")]
    public static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);

    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);

    [DllImport("user32.dll")]
    public static extern bool SetProcessDpiAwarenessContext(IntPtr value);

    [DllImport("user32.dll")]
    public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
}
'@

Add-Type -AssemblyName System.Drawing

[void][WpWin]::SetProcessDpiAwarenessContext([IntPtr]-4)
[void][WpWin]::SetThreadDpiAwarenessContext([IntPtr]-4)

$MainDesign = @(3007.0, 1189.0)
$NotaDesign = @(2564.0, 2705.0)
$PowerButton = @(49.0, 50.0, 130.0, 48.0)
$PlayButton = @(2270.0, 909.0, 131.0, 131.0)
$VideoField = @(1668.0, 180.0, 1212.0, 564.0)
$KassetteButton = @(103.0, 1033.0, 50.0, 50.0)
$NotaPlay = @(518.0, 1594.0, 130.0, 248.0)
$NotaPause = @(1792.0, 1585.0, 119.0, 271.0)
$NotaLogo = @(990.0, 1585.0, 590.0, 205.0)

function Send-Mouse {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y, [switch]$Right)

    $lparam = [IntPtr](($Y -shl 16) -bor ($X -band 0xFFFF))
    $down = 0x0201; $up = 0x0202
    if ($Right) { $down = 0x0204; $up = 0x0205 }
    [void][WpWin]::SendMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)  # WM_MOUSEMOVE
    Start-Sleep -Milliseconds 60
    [void][WpWin]::SendMessage($Hwnd, $down, [IntPtr]1, $lparam)
    Start-Sleep -Milliseconds 60
    [void][WpWin]::SendMessage($Hwnd, $up, [IntPtr]0, $lparam)
}

function Click-Design {
    param([IntPtr]$Hwnd, [double[]]$Rect, [double[]]$Design, [switch]$Right)

    $r = New-Object RECT
    [void][WpWin]::GetClientRect($Hwnd, [ref]$r)
    $w = $r.right - $r.left
    $h = $r.bottom - $r.top
    $x = [int](($Rect[0] + $Rect[2] / 2.0) * ($w / $Design[0]))
    $y = [int](($Rect[1] + $Rect[3] / 2.0) * ($h / $Design[1]))
    Send-Mouse -Hwnd $Hwnd -X $x -Y $y -Right:$Right
}

function Wait-LogPattern {
    param([string]$Path, [string]$Pattern, [int]$TimeoutSec)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if (Test-Path $Path) {
            $m = Select-String -Path $Path -Pattern $Pattern -ErrorAction SilentlyContinue |
                Select-Object -Last 1
            if ($m) { return $m.Line }
        }
        Start-Sleep -Milliseconds 200
    }
    return $null
}

function Find-WindowByPrefix {
    param([string]$Prefix)

    $script:found = [IntPtr]::Zero
    $script:prefix = $Prefix
    $callback = [EnumProc]{
        param($hwnd, $lparam)

        if (-not [WpWin]::IsWindowVisible($hwnd)) { return $true }
        $text = New-Object System.Text.StringBuilder 256
        [void][WpWin]::GetWindowTextW($hwnd, $text, 256)
        if ($text.ToString().StartsWith($script:prefix)) {
            $script:found = $hwnd
            return $false
        }
        return $true
    }
    [void][WpWin]::EnumWindows($callback, [IntPtr]::Zero)
    return $script:found
}

function Wait-Window {
    param([string]$Prefix, [int]$TimeoutSec)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $hwnd = Find-WindowByPrefix -Prefix $Prefix
        if ($hwnd -ne [IntPtr]::Zero) { return $hwnd }
        Start-Sleep -Milliseconds 200
    }
    return [IntPtr]::Zero
}

function Save-WindowShot {
    param([IntPtr]$Hwnd, [string]$Path)

    $rect = New-Object RECT
    [void][WpWin]::GetWindowRect($Hwnd, [ref]$rect)
    $w = $rect.right - $rect.left
    $h = $rect.bottom - $rect.top
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    [void][WpWin]::PrintWindow($Hwnd, $hdc, 2)   # PW_RENDERFULLCONTENT
    $g.ReleaseHdc($hdc)
    $g.Dispose()
    $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

# Яркость и разброс области снимка по долям ширины/высоты (0..1).
function Measure-Region {
    param([string]$ShotPath, [double]$Fx, [double]$Fy, [double]$Fw, [double]$Fh)

    $img = [System.Drawing.Bitmap]::FromFile($ShotPath)
    try {
        $x = [int]($img.Width * $Fx)
        $y = [int]($img.Height * $Fy)
        $w = [int]($img.Width * $Fw)
        $h = [int]($img.Height * $Fh)
        $sum = 0.0
        $sum2 = 0.0
        $count = 0
        $step = [Math]::Max(1, [int]($w / 160))
        for ($row = $y; $row -lt $y + $h; $row += $step) {
            for ($col = $x; $col -lt $x + $w; $col += $step) {
                $c = $img.GetPixel($col, $row)
                $luma = 0.299 * $c.R + 0.587 * $c.G + 0.114 * $c.B
                $sum += $luma
                $sum2 += $luma * $luma
                $count++
            }
        }
        $mean = $sum / $count
        $variance = [Math]::Max(0.0, $sum2 / $count - $mean * $mean)
        return @{ Mean = $mean; StdDev = [Math]::Sqrt($variance); Samples = $count }
    }
    finally {
        $img.Dispose()
    }
}

# Яркость и разброс области видеополя в design-координатах главного окна.
function Measure-VideoField {
    param([string]$ShotPath)

    $fx = $VideoField[0] / $MainDesign[0]
    $fy = $VideoField[1] / $MainDesign[1]
    $fw = $VideoField[2] / $MainDesign[0]
    $fh = $VideoField[3] / $MainDesign[1]
    return Measure-Region -ShotPath $ShotPath -Fx $fx -Fy $fy -Fw $fw -Fh $fh
}

$Exe = (Resolve-Path $Exe).Path
$Track = (Resolve-Path $Track).Path
$logPath = Join-Path (Split-Path $Exe) 'winplayer.log'
# Артефакты — в корневой target репозитория, а не рядом с exe: у debug-сборки
# это target\debug, и снимки прошлого прогона не должны подменять свежие.
$outDir = Join-Path $PSScriptRoot '..\target'
if (-not (Test-Path $outDir)) { $outDir = Split-Path $Exe }

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }

$env:RUST_LOG = 'wp=debug,wp_audio=debug,winplayer=info'
Write-Host "launch: $Exe"
Write-Host "video : $Track"
$process = Start-Process -FilePath $Exe -ArgumentList "`"$Track`"" -WorkingDirectory (Split-Path $Exe) -PassThru

try {
    $main = Wait-Window -Prefix 'WINPLAYER' -TimeoutSec $ReadyTimeoutSec
    if ($main -eq [IntPtr]::Zero) { throw 'main window not found' }
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'WINPLAYER ready' -TimeoutSec $ReadyTimeoutSec)) {
        throw 'main renderer did not become ready'
    }
    Start-Sleep -Milliseconds 800
    [void][WpWin]::SetForegroundWindow($main)

    Write-Host 'power on / play'
    Click-Design -Hwnd $main -Rect $PowerButton -Design $MainDesign
    Start-Sleep -Milliseconds 2600
    Click-Design -Hwnd $main -Rect $PlayButton -Design $MainDesign
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'Playback: playing' -TimeoutSec 15)) {
        throw 'playback did not start'
    }
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'video: \d+x\d+ .* fps' -TimeoutSec 20)) {
        throw 'video stream did not open'
    }
    Start-Sleep -Milliseconds $OpenWaitMs

    Write-Host 'shot: before'
    $before = Join-Path $outDir 'video_dark_before.png'
    Save-WindowShot -Hwnd $main -Path $before
    $first = Measure-VideoField -ShotPath $before
    Write-Host ("  video field: mean {0:N1}, stddev {1:N1}" -f $first.Mean, $first.StdDev)

    Write-Host 'fullscreen on/off'
    $field = @(($VideoField[0] + $VideoField[2] / 2.0), ($VideoField[1] + $VideoField[3] / 2.0), 1.0, 1.0)
    Click-Design -Hwnd $main -Rect $field -Design $MainDesign
    Start-Sleep -Milliseconds 120
    Click-Design -Hwnd $main -Rect $field -Design $MainDesign
    $full = Wait-Window -Prefix 'WINPLAYER VIDEO' -TimeoutSec 10
    if ($full -eq [IntPtr]::Zero) { throw 'fullscreen window not found' }
    Start-Sleep -Milliseconds 1500
    [void][WpWin]::SendMessage($full, 0x0100, [IntPtr]0x1B, [IntPtr]0)
    Start-Sleep -Milliseconds 800
    if ((Find-WindowByPrefix -Prefix 'WINPLAYER VIDEO') -ne [IntPtr]::Zero) {
        throw 'fullscreen did not close'
    }

    Write-Host 'kassette mode'
    Click-Design -Hwnd $main -Rect $KassetteButton -Design $MainDesign
    $cassette = Wait-Window -Prefix 'WINPLAYER CASSETTE' -TimeoutSec 15
    if ($cassette -eq [IntPtr]::Zero) { throw 'cassette window not found' }
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'WINPLAYER CASSETTE ready' -TimeoutSec $ReadyTimeoutSec)) {
        throw 'cassette renderer did not become ready'
    }
    Start-Sleep -Milliseconds 800

    Write-Host 'nota view'
    Send-Mouse -Hwnd $cassette -X 5 -Y 5 -Right
    $nota = Wait-Window -Prefix 'WINPLAYER NOTA-203' -TimeoutSec 15
    if ($nota -eq [IntPtr]::Zero) { throw 'nota window not found' }
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'NOTA-203 ready' -TimeoutSec $ReadyTimeoutSec)) {
        throw 'nota renderer did not become ready'
    }
    Start-Sleep -Milliseconds 800
    Write-Host 'pause / resume in nota'
    Click-Design -Hwnd $nota -Rect $NotaPause -Design $NotaDesign
    Start-Sleep -Milliseconds 700
    Click-Design -Hwnd $nota -Rect $NotaPlay -Design $NotaDesign
    Start-Sleep -Milliseconds 1200

    Write-Host 'back to main'
    Click-Design -Hwnd $nota -Rect $NotaLogo -Design $NotaDesign -Right
    if (-not (Wait-LogPattern -Path $logPath -Pattern 'kassette mode: off' -TimeoutSec 10)) {
        throw 'kassette mode did not exit'
    }
    Start-Sleep -Milliseconds 1500

    Write-Host 'shot: after'
    $after = Join-Path $outDir 'video_dark_after.png'
    Save-WindowShot -Hwnd $main -Path $after
    $second = Measure-VideoField -ShotPath $after
    Write-Host ("  video field: mean {0:N1}, stddev {1:N1}" -f $second.Mean, $second.StdDev)

    if ($WaitEnd) {
        Write-Host 'waiting for the end of the video'
        if (-not (Wait-LogPattern -Path $logPath -Pattern 'Track ended|No more tracks' -TimeoutSec 120)) {
            throw 'track did not end'
        }
        Start-Sleep -Milliseconds 1500
    }

    Write-Host 'fullscreen check'
    Click-Design -Hwnd $main -Rect $field -Design $MainDesign
    Start-Sleep -Milliseconds 120
    Click-Design -Hwnd $main -Rect $field -Design $MainDesign
    $full2 = Wait-Window -Prefix 'WINPLAYER VIDEO' -TimeoutSec 10
    if ($full2 -eq [IntPtr]::Zero) { throw 'fullscreen window not found' }
    Start-Sleep -Milliseconds 1500
    $fullShot = Join-Path $outDir 'video_dark_fullscreen.png'
    Save-WindowShot -Hwnd $full2 -Path $fullShot
    $fullStats = Measure-Region -ShotPath $fullShot -Fx 0.25 -Fy 0.25 -Fw 0.5 -Fh 0.5
    Write-Host ("  fullscreen center: mean {0:N1}, stddev {1:N1}" -f $fullStats.Mean, $fullStats.StdDev)
    [void][WpWin]::SendMessage($full2, 0x0100, [IntPtr]0x1B, [IntPtr]0)
    Start-Sleep -Milliseconds 600

    Write-Host ''
    Write-Host ("summary: before mean {0:N1}/stddev {1:N1}, after mean {2:N1}/stddev {3:N1}, fullscreen stddev {4:N1}" -f
        $first.Mean, $first.StdDev, $second.Mean, $second.StdDev, $fullStats.StdDev)
    # Чёрное поле — это ровный кадр: и яркость, и разброс почти нулевые.
    # Тёмная сцена фильма (например, чёрные титры) имеет заметный разброс,
    # поэтому проверяем оба условия сразу.
    if ($second.StdDev -lt 2.0 -and $second.Mean -lt 3.0) {
        Write-Host 'RESULT: FAIL (video field is blank after the mini modes)'
        exit 1
    }
    if ($fullStats.StdDev -lt 2.0 -and $fullStats.Mean -lt 3.0) {
        Write-Host 'RESULT: FAIL (fullscreen window is black)'
        exit 1
    }
    Write-Host 'RESULT: OK (video frame is back, fullscreen is not black)'
    exit 0
}
finally {
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
}
