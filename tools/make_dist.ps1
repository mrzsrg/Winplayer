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
#     assets\sprites\main_window\...
#     assets\sprites\playlist\...
#     assets\sprites\library\...
#     assets\sprites\kassettes\...
#     assets\sprites\nota_202\...
#     assets\sprites\audio for nota_202\...   (mp3-эффекты клавиш «Ноты»)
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

if (-not $SkipBuild) {
    & cargo build --release -p wp-app --manifest-path (Join-Path $root 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }
}

$exe = Join-Path $root 'target\release\winplayer.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw "не найден $exe" }

# Рабочий бинарник всегда один — в корне проекта, рядом с assets\.
$rootExe = Join-Path $root 'winplayer.exe'
Copy-Item -LiteralPath $exe -Destination $rootExe -Force
Write-Host "рабочий бинарник: $rootExe"

if ($ExeOnly) { return }

if (Test-Path -LiteralPath $Destination) {
    Remove-Item -LiteralPath $Destination -Recurse -Force
}
New-Item -ItemType Directory -Path $Destination -Force | Out-Null
Copy-Item -LiteralPath $exe -Destination $Destination

# Только PNG, layout.txt и mp3-эффекты: PSD-исходники весят больше 60 МБ
# и в рантайме не нужны. `vinyl_record_player` не читается кодом вовсе,
# поэтому не копируется.
$spriteDirs = @(
    'main_window', 'playlist', 'library', 'kassettes', 'nota_202',
    'audio for nota_202'
)
foreach ($dir in $spriteDirs) {
    $src = Join-Path $root "assets\sprites\$dir"
    if (-not (Test-Path -LiteralPath $src)) {
        Write-Warning "пропущен отсутствующий $src"
        continue
    }
    $dst = Join-Path $Destination "assets\sprites\$dir"
    Get-ChildItem -LiteralPath $src -Recurse -File |
        Where-Object { $_.Extension -in '.png', '.txt', '.mp3' } |
        ForEach-Object {
            $target = Join-Path $dst $_.FullName.Substring($src.Length).TrimStart('\')
            New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
            Copy-Item -LiteralPath $_.FullName -Destination $target
        }
}

$bytes = (Get-ChildItem -LiteralPath $Destination -Recurse -File | Measure-Object Length -Sum).Sum
Write-Host ("готово: {0} ({1:N1} МБ)" -f $Destination, ($bytes / 1MB))
Write-Host 'запуск на чужой машине: winplayer.exe из этой папки'
