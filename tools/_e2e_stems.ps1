# End-to-end проверка стемов («1-4» — вокал, «3-2» — инструментал) в собранном
# плеере, без участия человека.
#
# Запускает winplayer.exe с треком, включает питание, открывает кассету,
# правым кликом — «винил», правым кликом по опорному диску — «Ноту-202»,
# жмёт Play, а затем поочерёдно нажимает клавиши дорожек
# WM-сообщениями (как tools/_e2e_play.ps1 и _nota_axes_test.ps1). Проверяются:
#
#   1. защёлка клавиши видна на окне (PrintWindow-снимок полотна кнопки
#      до и после нажатия должен отличаться);
#   2. журнал: `Nota: stem ...` (нажатие дошло до приложения),
#      `Stem: preparing stems` / `loading ONNX Runtime` / `DirectML session
#      ready` / `separated` / `switched to separated stems` — полный путь
#      фонового разделения при первом нажатии;
#   3. повторные нажатия («3-2», отжим на микс, снова «1-4») идут уже из
#      кэша: `Stem: mode ... -> ...` без перекачки нейросети.
#
# Ожидание: трек сначала играет миксом (пока нейросеть разделяет), затем
# источник переключается на стемы с сохранением позиции.
#
# По умолчанию плеер остаётся запущен после прогона (клавиша -Kill гасит его).
#
# Запуск: pwsh -File tools/_e2e_stems.ps1

param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\winplayer.exe'),
    [string]$Track = (Join-Path $PSScriptRoot '..\target\stemtest\test_full.wav'),
    [int]$BootTimeoutSec = 90,
    [int]$WindowTimeoutSec = 20,
    [int]$SeparateTimeoutSec = 420,
    [int]$MinDiff = 6,
    [int]$Tolerance = 12,
    [switch]$Kill
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;

public struct RECT { public int left; public int top; public int right; public int bottom; }

public delegate bool EnumProc(IntPtr hwnd, IntPtr lparam);

public static class WpWin2 {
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

[void][WpWin2]::SetProcessDPIAware()

# Полотна окон и кнопки «Ноты» в design-координатах (wp-ui).
$MainDesign = @(3007.0, 1189.0)
$VinylDesign = @(2338.0, 1940.0)
$NotaDesign = @(2564.0, 2656.0)
$MainPower = @(49.0, 50.0, 130.0, 48.0)
$MainKassette = @(103.0, 1033.0, 50.0, 50.0)
# Опорный диск «винила» (VINYL_PLATTER = [136, 118, 1636, 1636]): правый
# клик по нему открывает «Ноту-202».
$VinylPlatter = @(954.0, 936.0, 10.0, 10.0)
$NotaPlay = @(518.0, 1545.0, 130.0, 248.0)
$NotaKey14 = @(259.0, 2075.0, 91.0, 89.0)
$NotaKey32 = @(259.0, 2213.0, 91.0, 89.0)
# Окно лент счётчика «Ноты» (NOTA_COUNTER_FRAME) и левая катушка (внутри
# диска, вокруг оси 633,633): на них проверяется «счётчик едет, катушки
# стоят» во время подготовки стемов.
$NotaCounterRect = @(1156.0, 1085.0, 191.0, 58.0)
$NotaReelRect = @(433.0, 433.0, 400.0, 400.0)

function Get-AppWindows {
    param([int]$ProcessId)

    $script:found = @{}
    $script:pid0 = [uint32]$ProcessId
    $callback = [EnumProc]{
        param($hwnd, $lparam)

        if (-not [WpWin2]::IsWindowVisible($hwnd)) { return $true }
        $owner = [uint32]0
        [void][WpWin2]::GetWindowThreadProcessId($hwnd, [ref]$owner)
        if ($owner -ne $script:pid0) { return $true }
        $text = New-Object System.Text.StringBuilder 256
        [void][WpWin2]::GetWindowTextW($hwnd, $text, 256)
        $title = $text.ToString()
        if ($title.StartsWith('WINPLAYER') -and -not $script:found.ContainsKey($title)) {
            $script:found[$title] = $hwnd
        }
        return $true
    }
    [void][WpWin2]::EnumWindows($callback, [IntPtr]::Zero)
    return $script:found
}

function Wait-Window {
    param([int]$ProcessId, [string]$Prefix, [int]$TimeoutMs)

    $deadline = (Get-Date).AddMilliseconds($TimeoutMs)
    while ((Get-Date) -lt $deadline) {
        $windows = Get-AppWindows -ProcessId $ProcessId
        # Точное имя важнее префикса: рядом с «WINPLAYER VINYL» теперь
        # открывается «WINPLAYER VINYL DJ», и оба начинаются одинаково.
        if ($windows.ContainsKey($Prefix)) { return $windows[$Prefix] }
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
    [void][WpWin2]::GetClientRect($Hwnd, [ref]$rect)
    return @(($rect.right - $rect.left), ($rect.bottom - $rect.top))
}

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
    $x = [int](($Rect[0] + $Rect[2] / 2.0) * ($size[0] / $Design[0]))
    $y = [int](($Rect[1] + $Rect[3] / 2.0) * ($size[1] / $Design[1]))
    $lparam = [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF))
    $down = 0x0204; $up = 0x0205
    if (-not $Right) { $down = 0x0201; $up = 0x0202 }
    [void][WpWin2]::PostMessage($Hwnd, 0x0200, [IntPtr]::Zero, $lparam)   # WM_MOUSEMOVE
    Start-Sleep -Milliseconds 120
    [void][WpWin2]::PostMessage($Hwnd, $down, [IntPtr]1, $lparam)
    Start-Sleep -Milliseconds 80
    [void][WpWin2]::PostMessage($Hwnd, $up, [IntPtr]0, $lparam)
}

function Get-ClientBitmap {
    param([IntPtr]$Hwnd, [int]$Width, [int]$Height)

    if ($Width -le 0 -or $Height -le 0) {
        throw "invalid client size ${Width}x$Height for hwnd $($Hwnd.ToInt64())"
    }
    $bitmap = [System.Drawing.Bitmap]::new($Width, $Height)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $hdc = $graphics.GetHdc()
    $ok = [WpWin2]::PrintWindow($Hwnd, $hdc, 2)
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
    for ($i = 0; $i -lt $First.Length; $i += 4) {
        foreach ($c in 0, 1, 2) {
            $delta = [Math]::Abs($First[$i + $c] - $Second[$i + $c])
            if ($delta -gt $Limit) { $changed++ }
        }
    }
    return $changed
}

function Get-DesignFrame {
    param([IntPtr]$Hwnd, [double[]]$Rect, [double[]]$Design)

    # Во время шторма (TDR, пересоздание swapchain'а) окно на миг может
    # отдать нулевой клиентский размер — Bitmap тогда падает с «Parameter
    # is not valid». Ждём живой размер до пяти попыток.
    $bitmap = $null
    for ($attempt = 0; $attempt -lt 5; $attempt++) {
        $size = Get-ClientSize -Hwnd $Hwnd
        if ($size[0] -gt 0 -and $size[1] -gt 0) {
            $bitmap = Get-ClientBitmap -Hwnd $Hwnd -Width $size[0] -Height $size[1]
            break
        }
        Start-Sleep -Milliseconds 400
    }
    if ($null -eq $bitmap) {
        throw "client size stayed zero for hwnd $($Hwnd.ToInt64())"
    }
    try {
        $scaleX = $bitmap.Width / $Design[0]
        $scaleY = $bitmap.Height / $Design[1]
        $x = [int][Math]::Round($Rect[0] * $scaleX)
        $y = [int][Math]::Round($Rect[1] * $scaleY)
        $w = [int][Math]::Round($Rect[2] * $scaleX)
        $h = [int][Math]::Round($Rect[3] * $scaleY)
        $x = [Math]::Max(0, [Math]::Min($x, $bitmap.Width - $w))
        $y = [Math]::Max(0, [Math]::Min($y, $bitmap.Height - $h))
        return ,(Get-Pixels -Bitmap $bitmap -X $x -Y $y -Width $w -Height $h)
    }
    finally {
        $bitmap.Dispose()
    }
}

$failures = New-Object System.Collections.ArrayList

function Add-Failure {
    param([string]$Message)
    [void]$failures.Add($Message)
    Write-Host "  !! $Message" -ForegroundColor Red
}

function Expect-Log {
    param([string]$Pattern, [int]$TimeoutMs, [string]$Label)

    $line = Wait-LogLine -Path $script:logPath -Pattern $Pattern -TimeoutMs $TimeoutMs
    if ($line) {
        Write-Host ("  ok  {0}" -f $Label)
    } else {
        Add-Failure "журнал: нет строки «$Label» ($Pattern)"
    }
    return $line
}

$Exe = (Resolve-Path $Exe).Path
$exeDir = Split-Path $Exe
$Track = (Resolve-Path $Track).Path
$script:logPath = Join-Path $exeDir 'winplayer.log'

Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
if (Test-Path $script:logPath) { Remove-Item -LiteralPath $script:logPath -Force }

Write-Host "launch: $Exe"
Write-Host "track : $Track"
$process = Start-Process -FilePath $Exe -ArgumentList "`"$Track`"" -WorkingDirectory $exeDir -PassThru

try {
    $main = Wait-Window -ProcessId $process.Id -Prefix 'WINPLAYER' -TimeoutMs ($BootTimeoutSec * 1000)
    if ($main -eq [IntPtr]::Zero) { throw 'главное окно WINPLAYER не найдено' }
    Expect-Log 'WINPLAYER ready' ($BootTimeoutSec * 1000) 'WINPLAYER ready' | Out-Null
    [void][WpWin2]::MoveWindow($main, 20, 20, 1204, 476, $true)
    Start-Sleep -Milliseconds 700

    Write-Host 'power on'
    Send-DesignClick -Hwnd $main -Rect $MainPower -Design $MainDesign
    Start-Sleep -Milliseconds 1500

    Write-Host 'open cassette'
    Send-DesignClick -Hwnd $main -Rect $MainKassette -Design $MainDesign
    $kassette = Wait-Window -ProcessId $process.Id -Prefix 'WINPLAYER CASSETTE' -TimeoutMs ($WindowTimeoutSec * 1000)
    if ($kassette -eq [IntPtr]::Zero) { throw 'окно кассеты не найдено' }
    Start-Sleep -Milliseconds 900

    # Правый клик по кассете открывает «винил» (event.rs: WindowKind::Kassette
    # → open_vinyl_view), а «Нота-202» — правый клик по опорному диску винила.
    Write-Host 'open vinyl (right click on the cassette)'
    $kassetteSize = Get-ClientSize -Hwnd $kassette
    $kcenter = @(0.0, 0.0, [double]$kassetteSize[0], [double]$kassetteSize[1])
    Send-DesignClick -Hwnd $kassette -Rect $kcenter -Design @([double]$kassetteSize[0], [double]$kassetteSize[1]) -Right
    $vinyl = Wait-Window -ProcessId $process.Id -Prefix 'WINPLAYER VINYL' -TimeoutMs ($WindowTimeoutSec * 1000)
    if ($vinyl -eq [IntPtr]::Zero) { throw 'окно «винила» не найдено' }
    Expect-Log 'WINPLAYER VINYL ready' ($WindowTimeoutSec * 1000) 'WINPLAYER VINYL ready' | Out-Null
    Start-Sleep -Milliseconds 500

    Write-Host 'open NOTA-202 (right click on the vinyl platter)'
    Send-DesignClick -Hwnd $vinyl -Rect $VinylPlatter -Design $VinylDesign -Right
    $nota = Wait-Window -ProcessId $process.Id -Prefix 'WINPLAYER NOTA-203' -TimeoutMs ($WindowTimeoutSec * 1000)
    if ($nota -eq [IntPtr]::Zero) { throw 'окно «Ноты» не найдено' }
    Expect-Log 'NOTA-203 ready' ($WindowTimeoutSec * 1000) 'NOTA-203 ready' | Out-Null

    # Окно во всю доступную высоту (как в _nota_axes_test.ps1).
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $limitHeight = [Math]::Min($screen.Height - 80, 1400)
    $scale = [Math]::Min($limitHeight / $NotaDesign[1], ($screen.Width * 0.60) / $NotaDesign[0])
    [void][WpWin2]::MoveWindow($nota, 20, 20,
        [int][Math]::Round($NotaDesign[0] * $scale),
        [int][Math]::Round($NotaDesign[1] * $scale), $true)
    [void][WpWin2]::SetWindowPos($nota, [IntPtr]1, 0, 0, 0, 0, 0x0013)
    Start-Sleep -Milliseconds 1200
    $notaSize = Get-ClientSize -Hwnd $nota
    Write-Host "nota client: $($notaSize[0])x$($notaSize[1])"

    Write-Host 'play'
    Send-DesignClick -Hwnd $nota -Rect $NotaPlay -Design $NotaDesign
    Start-Sleep -Milliseconds 1500
    # Строка `Playback started` пишется при открытии трека; если трек уже
    # открыт на старте, её может не быть — это не ошибка проверки.
    if (Wait-LogLine -Path $script:logPath -Pattern 'Playback started' -TimeoutMs 4000) {
        Write-Host '  ok  Playback started'
    } else {
        Write-Host '  ??  Playback started не найдено (трек мог открыться на старте)'
    }

    # ── «1-4»: первый стем трека — полный путь нейросети ──────────────────
    Write-Host ''
    Write-Host 'key 1-4 (vocals, first separation):'
    $key14Off = Get-DesignFrame -Hwnd $nota -Rect $NotaKey14 -Design $NotaDesign
    Send-DesignClick -Hwnd $nota -Rect $NotaKey14 -Design $NotaDesign
    Start-Sleep -Milliseconds 600
    $key14On = Get-DesignFrame -Hwnd $nota -Rect $NotaKey14 -Design $NotaDesign
    $diff = Compare-Pixels -First $key14Off -Second $key14On -Limit $Tolerance
    Write-Host ("  latch pixels: {0} changed" -f $diff)
    if ($diff -le $MinDiff) { Add-Failure 'защёлка «1-4» не видна на окне (клавиша не нажалась?)' }
    Expect-Log 'Nota: stem vocals' 5000 'Nota: stem vocals' | Out-Null
    Expect-Log 'Stem: preparing stems' 5000 'Stem: preparing stems' | Out-Null
    Expect-Log 'Stem: loading ONNX Runtime' 10000 'Stem: loading ONNX Runtime' | Out-Null
    $dml = Wait-LogLine -Path $script:logPath -Pattern 'DirectML session ready' -TimeoutMs 30000
    if ($dml) {
        Write-Host '  ok  DirectML session ready'
    } else {
        Write-Host '  ??  DirectML недоступен — смотрим, не упала ли сепарация на CPU'
    }
    # Прогресс пошёл: катушки «Ноты» замирают, а счётчик одометром
    # докручивается к проценту подготовки. В логе «preparing… N%» —
    # многоточие U+2026, поэтому в паттерне любые символы (устойчиво и к
    # кодировке файла).
    $prog = Wait-LogLine -Path $script:logPath -Pattern 'preparing.{1,3}50%' -TimeoutMs ($SeparateTimeoutSec * 1000)
    if (-not $prog) {
        Add-Failure 'прогресс сепарации не дошёл до 50%'
    } else {
        $c1 = Get-DesignFrame -Hwnd $nota -Rect $NotaCounterRect -Design $NotaDesign
        $r1 = Get-DesignFrame -Hwnd $nota -Rect $NotaReelRect -Design $NotaDesign
        Start-Sleep -Milliseconds 2500
        $c2 = Get-DesignFrame -Hwnd $nota -Rect $NotaCounterRect -Design $NotaDesign
        $r2 = Get-DesignFrame -Hwnd $nota -Rect $NotaReelRect -Design $NotaDesign
        $cd = Compare-Pixels -First $c1 -Second $c2 -Limit $Tolerance
        $rd = Compare-Pixels -First $r1 -Second $r2 -Limit $Tolerance
        if ($cd -lt $MinDiff) {
            Add-Failure ("счётчик не докручивается во время подготовки ({0} px)" -f $cd)
        } else {
            Write-Host ("  ok  счётчик докручивается: {0} px" -f $cd)
        }
        if ($rd -gt $MinDiff) {
            Add-Failure ("катушки крутятся во время подготовки ({0} px)" -f $rd)
        } else {
            Write-Host ("  ok  катушки замерли: {0} px" -f $rd)
        }
    }
    Expect-Log 'Stem: separated' ($SeparateTimeoutSec * 1000) 'Stem: separated' | Out-Null
    Expect-Log 'Stem: (switched to separated stems|opened ready stems)' 30000 'Stem: switched/opened stems' | Out-Null
    # Обработка шла без звука: по готовности дека снимается с паузы и
    # трек продолжает играть уже стемами.
    Expect-Log 'Stem: separation finished, resuming playback' 30000 'Stem: deck resumes after separation' | Out-Null
    # После удержания счётчика катушки должны раскрутиться.
    Start-Sleep -Milliseconds 1800
    $r3 = Get-DesignFrame -Hwnd $nota -Rect $NotaReelRect -Design $NotaDesign
    Start-Sleep -Milliseconds 1200
    $r4 = Get-DesignFrame -Hwnd $nota -Rect $NotaReelRect -Design $NotaDesign
    $rd2 = Compare-Pixels -First $r3 -Second $r4 -Limit $Tolerance
    if ($rd2 -lt $MinDiff) {
        Add-Failure ("катушки не раскрутились после сепарации ({0} px)" -f $rd2)
    } else {
        Write-Host ("  ok  катушки раскрутились после сепарации: {0} px" -f $rd2)
    }

    # ── «3-2»: инструментал из готового кэша ───────────────────────────────
    Write-Host ''
    Write-Host 'key 3-2 (instrumental, from cache):'
    $key32Off = Get-DesignFrame -Hwnd $nota -Rect $NotaKey32 -Design $NotaDesign
    Send-DesignClick -Hwnd $nota -Rect $NotaKey32 -Design $NotaDesign
    Start-Sleep -Milliseconds 600
    $key32On = Get-DesignFrame -Hwnd $nota -Rect $NotaKey32 -Design $NotaDesign
    $diff = Compare-Pixels -First $key32Off -Second $key32On -Limit $Tolerance
    Write-Host ("  latch pixels: {0} changed" -f $diff)
    if ($diff -le $MinDiff) { Add-Failure 'защёлка «3-2» не видна на окне' }
    Expect-Log 'Nota: stem instrumental' 5000 'Nota: stem instrumental' | Out-Null
    Expect-Log 'Stem: mode Vocals -> Instrumental' 5000 'Stem: mode Vocals -> Instrumental' | Out-Null

    # ── отжим «3-2»: возврат к миксу ───────────────────────────────────────
    Write-Host ''
    Write-Host 'key 3-2 again (unlatch to mix):'
    Send-DesignClick -Hwnd $nota -Rect $NotaKey32 -Design $NotaDesign
    Start-Sleep -Milliseconds 600
    Expect-Log 'Nota: stem mix' 5000 'Nota: stem mix' | Out-Null
    Expect-Log 'Stem: mode Instrumental -> Mix' 5000 'Stem: mode Instrumental -> Mix' | Out-Null

    # ── снова «1-4»: мгновенно из кэша ─────────────────────────────────────
    Write-Host ''
    Write-Host 'key 1-4 again (vocals from cache):'
    Send-DesignClick -Hwnd $nota -Rect $NotaKey14 -Design $NotaDesign
    Start-Sleep -Milliseconds 600
    Expect-Log 'Nota: stem vocals' 5000 'Nota: stem vocals (2nd)' | Out-Null
    Expect-Log 'Stem: mode Mix -> Vocals' 5000 'Stem: mode Mix -> Vocals' | Out-Null
}
catch {
    Add-Failure ([string]$_.Exception.Message)
}
finally {
    Write-Host ''
    Write-Host '── stem lines from log ──'
    Select-String -Path $script:logPath -Pattern 'Nota: stem|Stem:' -ErrorAction SilentlyContinue |
        ForEach-Object { Write-Host ("  " + $_.Line) }
    Write-Host ''
    if ($failures.Count -eq 0) {
        Write-Host 'RESULT: OK — все проверки стемов прошли' -ForegroundColor Green
    } else {
        Write-Host ("RESULT: {0} failures" -f $failures.Count) -ForegroundColor Red
        foreach ($f in $failures) { Write-Host "  - $f" }
    }
    if ($Kill -or $failures.Count -gt 0) {
        Get-Process winplayer -ErrorAction SilentlyContinue | Stop-Process -Force
    } else {
        Write-Host 'плеер оставлен запущенным (окно «Ноты» с выбранным вокалом)'
    }
}