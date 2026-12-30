# Собирает WINPLAYER, обновляет рабочий бинарник winplayer.exe в корне проекта
# и (по умолчанию) раскладывает переносной дистрибутив для флешки.
#
# Рабочий бинарник один — winplayer.exe в корне репозитория: рядом лежит
# assets\, поэтому его достаточно запустить двойным кликом. target\release и
# dist\ — генерируемые каталоги, руками их копировать не нужно.
#
# Раскладка дистрибутива (по умолчанию dist\winplayer):
#
#     winplayer.exe
#     run.bat                                 (launcher with a fallback to OpenGL)
#     README.txt                              (how to launch: exe vs run.bat)
#     assets\sprites\main_window\...
#     assets\sprites\playlist\...
#     assets\sprites\library\...
#     assets\sprites\kassettes\...
#     assets\sprites\nota_203\...
#     assets\sprites\vinyl_record_player\...
#     assets\sprites\vinyl_dj_player\...     (DJ-вертушка «винила»)
#     assets\sprites\audio_nota_203\...      (mp3-эффекты клавиш «Ноты»)
#     assets\sprites\audio_vinyl\...         (mp3-эффект кнопок «винила»)
#     assets\ort\...                         (onnxruntime.dll + DirectML.dll
#                                              для кнопок «1-4»/«3-2» — стемы)
#     assets\models\...                      (UVR-MDX-NET-Voc_FT.onnx, ~64 МБ;
#                                              если нет — плеер скачает сам)
#
# Этого достаточно: корень ресурсов ищется рядом с exe (см. `asset_root` в
# `crates/wp-app/src/main.rs`), а CRT вшита в бинарник статически
# (`.cargo/config.toml`, `-C target-feature=+crt-static`), поэтому в
# зависимостях остаются только системные DLL Windows 10/11 и VC++ Redistributable
# на чужой машине не нужен.
#
# Примеры:
#   pwsh tools/make_dist.ps1                 # собрать, обновить корневой exe, упаковать
#   pwsh tools/make_dist.ps1 -ExeOnly         # только собрать и обновить корневой exe
#   pwsh tools/make_dist.ps1 -SkipBuild       # упаковать готовый exe без пересборки
#   pwsh tools/make_dist.ps1 -Destination E:\WINPLAYER   # сразу на флешку
param(
    [string]$Destination = '',
    [switch]$SkipBuild,
    [switch]$ExeOnly
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $Destination) { $Destination = Join-Path $root 'dist\winplayer' }
$Destination = [System.IO.Path]::GetFullPath($Destination)

# Защита от опечатки в -Destination: ниже каталог удаляется целиком
# (`Remove-Item -Recurse -Force`). Корень диска, корень проекта и любой его
# предок — это не дистрибутив, а данные пользователя.
$trimmed = $Destination.TrimEnd('\', '/')
$driveRoot = [System.IO.Path]::GetPathRoot($Destination).TrimEnd('\', '/')
$rootFull = [System.IO.Path]::GetFullPath($root).TrimEnd('\', '/')
if ($trimmed -eq $driveRoot) {
    throw "refusing -Destination at a drive root: $Destination"
}
if ($trimmed -eq $rootFull) {
    throw "refusing -Destination at the project root: $Destination"
}
if ($rootFull.StartsWith($trimmed + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "refusing -Destination that contains the project: $Destination"
}

if (-not $SkipBuild) {
    & cargo build --release -p wp-app --manifest-path (Join-Path $root 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }
}

$exe = Join-Path $root 'target\release\winplayer.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw "не найден $exe" }

# Рабочий бинарник всегда один — в корне проекта, рядом с assets\.
$rootExe = Join-Path $root 'winplayer.exe'
Copy-Item -LiteralPath $exe -Destination $rootExe -Force
# Лаунчер с фолбэком на OpenGL кладём и в корень: на машинах со сломанным
# Vulkan-драйвером winplayer.exe падает до появления окна, а run.bat
# автоматически перезапускает плеер с WP_BACKEND=gl.
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'run.bat') -Destination (Join-Path $root 'run.bat') -Force
Write-Host "рабочий бинарник: $rootExe"

if ($ExeOnly) { return }

if (Test-Path -LiteralPath $Destination) {
    Remove-Item -LiteralPath $Destination -Recurse -Force
}
New-Item -ItemType Directory -Path $Destination -Force | Out-Null
Copy-Item -LiteralPath $exe -Destination $Destination
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'run.bat') -Destination (Join-Path $Destination 'run.bat')
# Инструкция для пользователей дистрибутива: exe vs run.bat.
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'README-dist.txt') -Destination (Join-Path $Destination 'README.txt')

# Только PNG, layout.txt и mp3-эффекты: PSD-исходники в рантайме не нужны
# (в списке каталогов ниже их папок нет, поэтому они и не копируются).
$spriteDirs = @(
    'main_window', 'playlist', 'library', 'kassettes', 'nota_203',
    'vinyl_record_player', 'vinyl_dj_player', 'video_control', 'audio_nota_203', 'audio_vinyl'
)
foreach ($dir in $spriteDirs) {
    $src = Join-Path $root "assets\sprites\$dir"
    if (-not (Test-Path -LiteralPath $src)) {
        Write-Warning "пропущен отсутствующий $src"
        continue
    }
    $dst = Join-Path $Destination "assets\sprites\$dir"
    Get-ChildItem -LiteralPath $src -Recurse -File |
        Where-Object { $_.Extension -in '.png', '.txt', '.mp3', '.wav' } |
        ForEach-Object {
            $target = Join-Path $dst $_.FullName.Substring($src.Length).TrimStart('\')
            New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
            Copy-Item -LiteralPath $_.FullName -Destination $target
        }
}

# Стемы («1-4»/«3-2» на «Ноте»): runtime ONNX Runtime/DirectML и модель
# UVR MDX-Net. Копируются, если лежат в проекте; отсутствующую модель
# плеер скачает сам при первом использовании (см. crates/wp-audio/src/stem.rs).
foreach ($dir in @('ort', 'models')) {
    $src = Join-Path $root "assets\$dir"
    if (-not (Test-Path -LiteralPath $src)) {
        Write-Warning "пропущен отсутствующий $src (плеер скачает модель сам)"
        continue
    }
    $dst = Join-Path $Destination "assets\$dir"
    New-Item -ItemType Directory -Path $dst -Force | Out-Null
    Get-ChildItem -LiteralPath $src -Recurse -File |
        ForEach-Object {
            $target = Join-Path $dst $_.FullName.Substring($src.Length).TrimStart('\')
            New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
            Copy-Item -LiteralPath $_.FullName -Destination $target -Force
        }
}

$bytes = (Get-ChildItem -LiteralPath $Destination -Recurse -File | Measure-Object Length -Sum).Sum
Write-Host ("готово: {0} ({1:N1} МБ)" -f $Destination, ($bytes / 1MB))
Write-Host 'запуск на чужой машине: run.bat из этой папки (winplayer.exe — при здоровом Vulkan-драйвере)'
