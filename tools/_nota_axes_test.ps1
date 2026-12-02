# Проверка вращения осей «Ноты-203» и клавиши СШП — без человека.
#
# Пустой плейлист — это прибор без катушек и без плёнки: спрайты `nota_reel_*`
# не рисуются, но прижимные шайбы и их винты остаются на осях. Лента оси не
# связывает, поэтому мотор гонит только ведущий узел: на Play и FF — правую
# (принимающую) ось, на Rewind — левую (см. `nota_advance_reels` в wp-ui).
# Проверка ловит и обратное: подающая ось не должна дрогнуть на прямом ходе.
#
# В конце скрипт жмёт клавишу СШП (нажатый слой отличается от отжатого),
# тянет мышью регулятор глубины (метка поворачивается) и снова отжимает
# клавишу; журнал подтверждает `Nota: noise reduction on/off`, а панель
# сохраняется в target\nota_noise.png.
#
# Фокус окну не нужен: кнопки нажимаются сообщениями WM_MOUSEMOVE и
# WM_LBUTTONDOWN/UP (как в tools/_e2e_play.ps1), а кадры снимаются PrintWindow,
# поэтому проверку можно гонять при любой раскладке окон. Сравниваются две
# копии области винта: вращение меняет пиксели, покой — нет.
#
# Ожидание:
#   Play   -> правая ось крутится, левая стоит;
#   Stop   -> обе стоят (инерционный кивок живёт 0,1 с и к замеру гаснет);
#   Rewind -> левая ось крутится, правая стоит;
#   FF     -> правая ось крутится, левая стоит.
#
# Скрипт сам запускает собранный `winplayer.exe` и на время прогона закрывает
# уже запущенный плеер: проверка идёт на пустом плейлисте, а трек из командной
# строки надел бы на прибор катушки. `-Keep` оставляет окно после прогона.
#
# Запуск: pwsh -File tools/_nota_axes_test.ps1

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\winplayer.exe'),
    [int]$BootWaitMs = 5000,
    [int]$WindowWaitMs = 6000,
    [int]$SampleMs = 420,
    [int]$SettleMs = 700,
    [int]$NotaHeight = 1000,
    [int]$MinDiff = 6,
    [int]$Tolerance = 12,
    [switch]$Keep
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;

public struct RECT { public int left; public int top; public int right; public int bottom; }

public delegate bool EnumProc(IntPtr hwnd, IntPtr lparam);

public static class WpWin {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc proc, IntPtr lparam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr hwnd, StringBuilder text, int count);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr hwnd, int x, int y, int cx, int cy, bool repaint);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
}
'@
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms

[void][WpWin]::SetProcessDPIAware()

# Полотна окон: design-единицы (см. `design_size` в wp-ui и main.rs).
$MainDesign = @(3007.0, 1189.0)
$NotaDesign = @(2564.0, 2705.0)

# Кнопки главного окна и «Ноты» (design-прямоугольники из wp-ui).
$MainPower = @(49.0, 50.0, 130.0, 48.0)
$MainKassette = @(103.0, 1033.0, 50.0, 50.0)
$NotaPlay = @(518.0, 1594.0, 130.0, 248.0)
$NotaStop = @(382.0, 1413.0, 286.0, 101.0)
$NotaPrev = @(375.0, 1594.0, 150.0, 255.0)
$NotaNext = @(663.0, 1594.0, 125.0, 262.0)
# СШП: клавиша-защёлка и регулятор глубины (пятая ручка панели).
$NotaNoise = @(2229.0, 2128.0, 80.0, 81.0)
$NotaNoiseKnob = @(2224.0, 2411.0, 139.0, 139.0)

# Винты на осях: `nota_spool_axis_left/right` — единственное, что вращается,
# когда на приборе нет катушек. Прямоугольники — полотна этих спрайтов.
$AxisLeft = @(582.0, 644.0, 56.0, 56.0)
$AxisRight = @(1932.0, 643.0, 55.0, 55.0)


function Get-AppWindows {
    param([int]$ProcessId)

    $script:found = @{}
    $script:pid0 = [uint32]$ProcessId
    $callback = [EnumProc]{
        param($hwnd, $lparam)

        if (-not [WpWin]::IsWindowVisible($hwnd)) { return $true }
        $owner = [uint32]0
        [void][WpWin]::GetWindowThreadProcessId($hwnd, [ref]$owner)
        if ($owner -ne $script:pid0) { return $true }
        $text = New-Object System.Text.StringBuilder 256
        [void][WpWin]::GetWindowTextW($hwnd, $text, 256)
        $title = $text.ToString()
        if ($title.StartsWith('WINPLAYER') -and -not $script:found.ContainsKey($title)) {
            $script:found[$title] = $hwnd
        }
        return $true
    }
    [void][WpWin]::EnumWindows($callback, [IntPtr]::Zero)
    return $script:found
}

function Wait-Window {
    param([int]$ProcessId, [string]$Prefix, [int]$TimeoutMs)

    $deadline = (Get-Date).AddMilliseconds($TimeoutMs)
    while ((Get-Date) -lt $deadline) {
        $windows = Get-AppWindows -ProcessId $ProcessId
        foreach ($title in $windows.Keys) {
            if ($title.StartsWith($Prefix)) { return $windows[$title] }
        }
        Start-Sleep -Milliseconds 200
    }
    return [IntPtr]::Zero
}

function Get-ClientSize {
    param([IntPtr]$Hwnd)

    $rect = New-Object RECT
    [void][WpWin]::GetClientRect($Hwnd, [ref]$rect)
    return @(($rect.right - $rect.left), ($rect.bottom - $rect.top))
}

# Ждёт строку журнала (рендерер «Ноты» грузит спрайты дольше, чем создаётся окно).
function Wait-LogLine {
    param([string]$Path, [string]$Pattern, [int]$TimeoutMs)

    $deadline = (Get-Date).AddMilliseconds($TimeoutMs)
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

function Send-DesignClick {
    param([IntPtr]$Hwnd, [double[]]$Rect, [double[]]$Design, [switch]$Right)

    $size = Get-ClientSize -Hwnd $Hwnd
    # Масштаб считается по каждой оси отдельно: MoveWindow задаёт клиентский
    # размер точно, но округление до целых пикселей делает его чуть неравным.
    $x = [int](($Rect[0] + $Rect[2] / 2.0) * ($size[0] / $Design[0]))
    $y = [int](($Rect[1] + $Rect[3] / 2.0) * ($size[1] / $Design[1]))
    $lparam = [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF))
    $down = 0x0204; $up = 0x0205
    if (-not $Right) { $down = 0x0201; $up = 0x0202 }
    [void][WpWin]::PostMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)   # WM_MOUSEMOVE
    Start-Sleep -Milliseconds 120
    [void][WpWin]::PostMessage($Hwnd, $down, [IntPtr]1, $lparam)
    Start-Sleep -Milliseconds 80
    [void][WpWin]::PostMessage($Hwnd, $up, [IntPtr]0, $lparam)
    Write-Host ("    click design {0:N0},{1:N0} -> client {2},{3}" -f ($Rect[0] + $Rect[2] / 2.0), ($Rect[1] + $Rect[3] / 2.0), $x, $y)
}

# Тянет регулятор: захват в центре, одно движение мыши на Dy и отпускание.
# `Dy` — смещение в пикселях окна (плюс — вниз, как ось Y на экране).
# Один шаг, а не серия: Windows схлопывает очередь WM_MOUSEMOVE, и из пачки
# сообщений окно может увидеть только первое — уровень тогда сдвинется лишь
# на шаг, а не на весь ход.
function Send-DesignDrag {
    param([IntPtr]$Hwnd, [double[]]$Rect, [double[]]$Design, [int]$Dy = 60)

    $size = Get-ClientSize -Hwnd $Hwnd
    $x = [int](($Rect[0] + $Rect[2] / 2.0) * ($size[0] / $Design[0]))
    $y = [int](($Rect[1] + $Rect[3] / 2.0) * ($size[1] / $Design[1]))
    $lparam = [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF))
    [void][WpWin]::PostMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)   # WM_MOUSEMOVE
    Start-Sleep -Milliseconds 80
    [void][WpWin]::PostMessage($Hwnd, 0x0201, [IntPtr]1, $lparam)        # WM_LBUTTONDOWN
    Start-Sleep -Milliseconds 80
    $moveY = $y + $Dy
    $move = [IntPtr](($moveY -shl 16) -bor ($x -band 0xFFFF))
    [void][WpWin]::PostMessage($Hwnd, 0x0200, [IntPtr]::Zero, $move)     # WM_MOUSEMOVE (ход)
    Start-Sleep -Milliseconds 120
    [void][WpWin]::PostMessage($Hwnd, 0x0202, [IntPtr]0, $move)          # WM_LBUTTONUP
    Write-Host ("    drag design {0:N0},{1:N0} by {2} px" -f ($Rect[0] + $Rect[2] / 2.0), ($Rect[1] + $Rect[3] / 2.0), $Dy)
}

# Пиксели прямоугольника в design-координатах текущего кадра окна.
# Размер клиента запрашивается каждый раз: окно «Ноты» открывается в
# base_size, и если оно успело измениться, старый размер дал бы пустой вырез.
function Get-DesignFrame {
    param([IntPtr]$Hwnd, [double[]]$Rect)

    $size = Get-ClientSize -Hwnd $Hwnd
    $bitmap = Get-ClientBitmap -Hwnd $Hwnd -Width $size[0] -Height $size[1]
    try {
        return ,(Get-DesignCrop -Bitmap $bitmap -Rect $Rect -Design $NotaDesign)
    }
    finally {
        $bitmap.Dispose()
    }
}

function Get-ClientBitmap {
    param([IntPtr]$Hwnd, [int]$Width, [int]$Height)

    $bitmap = [System.Drawing.Bitmap]::new($Width, $Height)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $hdc = $graphics.GetHdc()
    # PW_RENDERFULLCONTENT: копия содержимого окна вместе с GPU-слоем, без
    # вывода окна на передний план.
    $ok = [WpWin]::PrintWindow($Hwnd, $hdc, 2)
    $graphics.ReleaseHdc($hdc)
    $graphics.Dispose()
    if (-not $ok) {
        $bitmap.Dispose()
        throw "PrintWindow failed for hwnd $($Hwnd.ToInt64())"
    }
    return $bitmap
}

function Get-Pixels {
    param([System.Drawing.Bitmap]$Bitmap, [int]$X, [int]$Y, [int]$Width, [int]$Height)

    $rect = [System.Drawing.Rectangle]::new($X, $Y, $Width, $Height)
    $bits = $Bitmap.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        # Stride у заблокированной подобласти — шаг ВСЕЙ битмапы, а не вырезки:
        # копировать одним куском нельзя, иначе в сравнение попадут соседние
        # области окна. Строки переносим по одной, ровно по ширине вырезки.
        $rowBytes = $Width * 4
        $bytes = New-Object byte[] ($rowBytes * $Height)
        for ($row = 0; $row -lt $Height; $row++) {
            $source = [IntPtr]::Add($bits.Scan0, $row * $bits.Stride)
            [System.Runtime.InteropServices.Marshal]::Copy($source, $bytes, $row * $rowBytes, $rowBytes)
        }
    }
    finally {
        $Bitmap.UnlockBits($bits)
    }
    return ,$bytes
}

function Compare-Pixels {
    param([byte[]]$First, [byte[]]$Second, [int]$Limit)

    $changed = 0
    $sum = 0.0
    for ($i = 0; $i -lt $First.Length; $i += 4) {
        foreach ($c in 0, 1, 2) {
            $delta = [Math]::Abs($First[$i + $c] - $Second[$i + $c])
            $sum += $delta
            if ($delta -gt $Limit) { $changed++ }
        }
    }
    $channel = $First.Length / 4 * 3
    $mean = 0.0
    if ($channel -gt 0) { $mean = $sum / $channel }
    return @{ Changed = $changed; Mean = $mean }
}

function Get-DesignCrop {
    param([System.Drawing.Bitmap]$Bitmap, [double[]]$Rect, [double[]]$Design)

    $scaleX = $Bitmap.Width / $Design[0]
    $scaleY = $Bitmap.Height / $Design[1]
    $x = [int][Math]::Round($Rect[0] * $scaleX)
    $y = [int][Math]::Round($Rect[1] * $scaleY)
    $w = [int][Math]::Round($Rect[2] * $scaleX)
    $h = [int][Math]::Round($Rect[3] * $scaleY)
    $x = [Math]::Max(0, [Math]::Min($x, $Bitmap.Width - $w))
    $y = [Math]::Max(0, [Math]::Min($y, $Bitmap.Height - $h))
    return Get-Pixels -Bitmap $Bitmap -X $x -Y $y -Width $w -Height $h
}


# Снимает три кадра подряд и берёт наибольшую разницу по каждой оси: за один
# интервал винт может повернуться почти на пол-оборота, и тогда одна пара
# кадров совпадёт — соседняя пара так не совпадёт.
function Measure-AxisMotion {
    param([IntPtr]$Hwnd)

    $size = Get-ClientSize -Hwnd $Hwnd
    $frames = @()
    for ($i = 0; $i -lt 3; $i++) {
        $bitmap = Get-ClientBitmap -Hwnd $Hwnd -Width $size[0] -Height $size[1]
        $frames += ,@{
            Left = Get-DesignCrop -Bitmap $bitmap -Rect $AxisLeft -Design $NotaDesign
            Right = Get-DesignCrop -Bitmap $bitmap -Rect $AxisRight -Design $NotaDesign
        }
        $bitmap.Dispose()
        if ($i -lt 2) { Start-Sleep -Milliseconds $SampleMs }
    }

    $left = 0; $leftMean = 0.0
    $right = 0; $rightMean = 0.0
    for ($i = 1; $i -lt 3; $i++) {
        $l = Compare-Pixels -First $frames[0].Left -Second $frames[$i].Left -Limit $Tolerance
        $r = Compare-Pixels -First $frames[0].Right -Second $frames[$i].Right -Limit $Tolerance
        if ($l.Changed -gt $left) { $left = $l.Changed }
        if ($l.Mean -gt $leftMean) { $leftMean = $l.Mean }
        if ($r.Changed -gt $right) { $right = $r.Changed }
        if ($r.Mean -gt $rightMean) { $rightMean = $r.Mean }
    }
    return @{ Left = $left; LeftMean = $leftMean; Right = $right; RightMean = $rightMean }
}

function Write-Motion {
    param([string]$Phase, [hashtable]$Motion)

    Write-Host ("  {0,-7} left: {1,5} px (mean {2:N2})   right: {3,5} px (mean {4:N2})" -f $Phase, $Motion.Left, $Motion.LeftMean, $Motion.Right, $Motion.RightMean)
}

$Exe = (Resolve-Path $Exe).Path
$exeDir = Split-Path $Exe
$logPath = Join-Path $exeDir 'winplayer.log'

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
if (Test-Path $logPath) { Remove-Item -LiteralPath $logPath -Force }

# Пустой плейлист — это и есть предмет проверки: трек в командной строке не
# передаём, чтобы на приборе не появилось ни катушек, ни плёнки.
Write-Host "launch: $Exe (empty playlist)"
$process = Start-Process -FilePath $Exe -WorkingDirectory $exeDir -PassThru
$failures = New-Object System.Collections.ArrayList

try {
    $main = Wait-Window -ProcessId $process.Id -Prefix 'WINPLAYER' -TimeoutMs $BootWaitMs
    if ($main -eq [IntPtr]::Zero) { throw 'main window WINPLAYER not found' }

    # Главное окно — фиксированного размера: кнопки жмутся по design-координатам,
    # и масштаб должен быть предсказуемым.
    [void][WpWin]::MoveWindow($main, 20, 20, 1204, 476, $true)
    Start-Sleep -Milliseconds 600
    $mainSize = Get-ClientSize -Hwnd $main
    Write-Host "main client: $($mainSize[0])x$($mainSize[1])"

    Write-Host 'power on'
    Send-DesignClick -Hwnd $main -Rect $MainPower -Design $MainDesign
    Start-Sleep -Milliseconds 1200

    Write-Host 'open cassette'
    Send-DesignClick -Hwnd $main -Rect $MainKassette -Design $MainDesign
    $kassette = Wait-Window -ProcessId $process.Id -Prefix 'WINPLAYER CASSETTE' -TimeoutMs $WindowWaitMs
    if ($kassette -eq [IntPtr]::Zero) { throw 'cassette window not found' }
    Write-Host "  cassette hwnd=$($kassette.ToInt64())"
    Start-Sleep -Milliseconds 800

    Write-Host 'open NOTA-203 (right click on the cassette)'
    $kassetteSize = Get-ClientSize -Hwnd $kassette
    $center = @(0.0, 0.0, [double]$kassetteSize[0], [double]$kassetteSize[1])
    Send-DesignClick -Hwnd $kassette -Rect $center -Design @([double]$kassetteSize[0], [double]$kassetteSize[1]) -Right
    $nota = Wait-Window -ProcessId $process.Id -Prefix 'WINPLAYER NOTA-203' -TimeoutMs $WindowWaitMs
    if ($nota -eq [IntPtr]::Zero) { throw 'nota window not found' }
    Write-Host "  nota hwnd=$($nota.ToInt64())"

    # Окно создаётся сразу, а рендерер грузит спрайты ещё десятки секунд
    # (особенно в debug). Размер окна приложение выставляет после загрузки
    # (`open_nota_view`), поэтому ждём строку готовности: иначе наш MoveWindow
    # ниже перезапишется размером base_size.
    if (-not (Wait-LogLine -Path $logPath -Pattern 'NOTA-203 ready' -TimeoutMs $WindowWaitMs)) {
        throw 'nota renderer did not become ready'
    }

    # Окно «Ноты» — во всю доступную высоту: винт оси занимает 56 design-единиц,
    # и на мелком окне от него остаётся десяток пикселей. Выше экрана окно не
    # поднимаем: Windows тогда подрезает его, и масштаб перестаёт совпадать.
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $limitHeight = [Math]::Min($screen.Height - 80, $NotaHeight)
    $scale = [Math]::Min($limitHeight / $NotaDesign[1], ($screen.Width * 0.60) / $NotaDesign[0])
    $notaWidth = [int][Math]::Round($NotaDesign[0] * $scale)
    $notaHeight = [int][Math]::Round($NotaDesign[1] * $scale)
    [void][WpWin]::MoveWindow($nota, 20, 20, $notaWidth, $notaHeight, $true)
    # Окно отправляем в самый низ z-порядка: проверка не должна ни забирать
    # фокус, ни всплывать поверх других программ. PrintWindow снимает и такое
    # окно — этим проверка и отличается от снимка экрана.
    [void][WpWin]::SetWindowPos($nota, [IntPtr]1, 0, 0, 0, 0, 0x0013)   # HWND_BOTTOM | SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE
    Start-Sleep -Milliseconds 900
    $notaSize = Get-ClientSize -Hwnd $nota
    Write-Host "nota client: $($notaSize[0])x$($notaSize[1])"

    Write-Host ''
    Write-Host 'probes:'

    # Покой: без нажатий оси стоять обязаны — иначе замеры ниже ничего не значат.
    $idle = Measure-AxisMotion -Hwnd $nota
    Write-Motion -Phase 'idle' -Motion $idle
    if ($idle.Left -gt $MinDiff -or $idle.Right -gt $MinDiff) {
        [void]$failures.Add('idle: оси дрогнули без нажатий')
    }

    Write-Host '  play'
    Send-DesignClick -Hwnd $nota -Rect $NotaPlay -Design $NotaDesign
    Start-Sleep -Milliseconds 500
    $play = Measure-AxisMotion -Hwnd $nota
    Write-Motion -Phase 'play' -Motion $play
    if ($play.Right -le $MinDiff) { [void]$failures.Add('play: правая ось стоит') }
    if ($play.Left -gt $MinDiff) { [void]$failures.Add('play: левая ось крутится, а без ленты должна стоять') }

    Write-Host '  stop'
    Send-DesignClick -Hwnd $nota -Rect $NotaStop -Design $NotaDesign
    Start-Sleep -Milliseconds $SettleMs
    $stop = Measure-AxisMotion -Hwnd $nota
    Write-Motion -Phase 'stop' -Motion $stop
    if ($stop.Left -gt $MinDiff -or $stop.Right -gt $MinDiff) {
        [void]$failures.Add('stop: оси не остановились')
    }

    Write-Host '  rewind'
    Send-DesignClick -Hwnd $nota -Rect $NotaPrev -Design $NotaDesign
    Start-Sleep -Milliseconds 500
    $rewind = Measure-AxisMotion -Hwnd $nota
    Write-Motion -Phase 'rewind' -Motion $rewind
    if ($rewind.Left -le $MinDiff) { [void]$failures.Add('rewind: левая ось стоит') }
    if ($rewind.Right -gt $MinDiff) { [void]$failures.Add('rewind: правая ось крутится, а должна стоять') }

    Write-Host '  stop'
    Send-DesignClick -Hwnd $nota -Rect $NotaStop -Design $NotaDesign
    Start-Sleep -Milliseconds $SettleMs

    Write-Host '  ff'
    Send-DesignClick -Hwnd $nota -Rect $NotaNext -Design $NotaDesign
    Start-Sleep -Milliseconds 500
    $ff = Measure-AxisMotion -Hwnd $nota
    Write-Motion -Phase 'ff' -Motion $ff
    if ($ff.Right -le $MinDiff) { [void]$failures.Add('ff: правая ось стоит') }
    if ($ff.Left -gt $MinDiff) { [void]$failures.Add('ff: левая ось крутится, а должна стоять') }

    Write-Host '  stop'
    Send-DesignClick -Hwnd $nota -Rect $NotaStop -Design $NotaDesign

    # СШП: клавиша-защёлка нажимается при включении шумопонижения и отжимается
    # при выключении, а регулятор справа от неё поворачивается мышью.
    Write-Host ''
    Write-Host 'СШП:'
    $noiseSize = Get-ClientSize -Hwnd $nota
    Write-Host ("  client: {0}x{1}" -f $noiseSize[0], $noiseSize[1])
    $buttonOff = Get-DesignFrame -Hwnd $nota -Rect $NotaNoise
    Write-Host '  noise on'
    Send-DesignClick -Hwnd $nota -Rect $NotaNoise -Design $NotaDesign
    Start-Sleep -Milliseconds 400
    $buttonOn = Get-DesignFrame -Hwnd $nota -Rect $NotaNoise
    $buttonDiff = Compare-Pixels -First $buttonOff -Second $buttonOn -Limit $Tolerance
    Write-Host ("  button: {0} px changed (mean {1:N2})" -f $buttonDiff.Changed, $buttonDiff.Mean)
    if ($buttonDiff.Changed -le $MinDiff) { [void]$failures.Add('СШП: клавиша не нажалась') }

    # Ручка по умолчанию стоит на полной глубине: вниз — уменьшаем.
    $knobBefore = Get-DesignFrame -Hwnd $nota -Rect $NotaNoiseKnob
    Write-Host '  noise knob'
    Send-DesignDrag -Hwnd $nota -Rect $NotaNoiseKnob -Design $NotaDesign -Dy 60
    Start-Sleep -Milliseconds 400
    $knobAfter = Get-DesignFrame -Hwnd $nota -Rect $NotaNoiseKnob
    $knobDiff = Compare-Pixels -First $knobBefore -Second $knobAfter -Limit $Tolerance
    Write-Host ("  knob: {0} px changed (mean {1:N2})" -f $knobDiff.Changed, $knobDiff.Mean)
    if ($knobDiff.Changed -le $MinDiff) { [void]$failures.Add('СШП: регулятор не повернулся') }

    # Скриншот панели с включённой СШП и повёрнутым регулятором — для
    # визуальной сверки с PSD (PrintWindow снимает окно без фокуса).
    $shot = Get-ClientBitmap -Hwnd $nota -Width $notaSize[0] -Height $notaSize[1]
    $outDir = Join-Path $PSScriptRoot '..\target'
    if (-not (Test-Path $outDir)) { $outDir = $PSScriptRoot }
    $shotPath = Join-Path $outDir 'nota_noise.png'
    $shot.Save($shotPath, [System.Drawing.Imaging.ImageFormat]::Png)
    $shot.Dispose()
    Write-Host "  screenshot: $shotPath"

    Write-Host '  noise off'
    Send-DesignClick -Hwnd $nota -Rect $NotaNoise -Design $NotaDesign
    Start-Sleep -Milliseconds 400

    # Журнал подтверждает, что клики дошли до приложения, а не только до окон.
    Write-Host ''
    if (Test-Path $logPath) {
        $log = Get-Content -LiteralPath $logPath
        $power = @($log | Select-String -Pattern 'Power: on').Count
        $mode = @($log | Select-String -Pattern 'nota mode: on').Count
        Write-Host ("log: 'Power: on' = {0}, 'nota mode: on' = {1}" -f $power, $mode)
        $noiseOn = @($log | Select-String -Pattern 'Nota: noise reduction on').Count
        $noiseOff = @($log | Select-String -Pattern 'Nota: noise reduction off').Count
        Write-Host ("log: СШП включена = {0}, выключена = {1}" -f $noiseOn, $noiseOff)
        # Уровень печатается при отжатии клавиши, уже после хода регулятора:
        # он должен уйти вниз от полной глубины, иначе ручка не доехала до звука.
        $levelLine = $log |
            Select-String -Pattern 'Nota: noise reduction off \(level ([0-9.]+)\)' |
            Select-Object -Last 1
        if ($levelLine) {
            $level = [double]$levelLine.Matches[0].Groups[1].Value
            Write-Host ("log: глубина СШП после регулятора = {0:N2}" -f $level)
            if ($level -gt 0.99) { [void]$failures.Add('СШП: регулятор не дошёл до звука') }
        } else {
            [void]$failures.Add('log: уровень СШП не записан')
        }
        if ($power -lt 1) { [void]$failures.Add('log: питание не включилось') }
        if ($mode -lt 1) { [void]$failures.Add('log: окно «Ноты» не открылось') }
        if ($noiseOn -lt 1) { [void]$failures.Add('log: СШП не включилась') }
        if ($noiseOff -lt 1) { [void]$failures.Add('log: СШП не отжалась') }
    } else {
        [void]$failures.Add("log not found: $logPath")
    }
}
finally {
    if (-not $Keep) {
        Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    }
}

Write-Host ''
if ($failures.Count -eq 0) {
    Write-Host 'RESULT: OK (leading axis spins on Play/Rewind/FF, feeding axis stands, СШП latches)'
    exit 0
}
Write-Host 'RESULT: FAIL'
foreach ($failure in $failures) { Write-Host "  - $failure" }
exit 1



