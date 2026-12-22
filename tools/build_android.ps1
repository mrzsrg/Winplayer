# Собирает Android APK «Ноты-203» (обёртка Capacitor поверх PWA).
#
# Требования:
#   - Node.js 24+ (Capacitor 9);
#   - JDK 21 (например, Temurin 21);
#   - Android SDK: platform-tools, platforms;android-37.0, build-tools;37.0.0.
#
# Пути к JDK/SDK ищутся в JAVA_HOME / ANDROID_HOME, а если они не заданы —
# в %LOCALAPPDATA%\Android\jdk-21 и %LOCALAPPDATA%\Android\Sdk.
#
# Результат (debug-подпись, для проверки на устройстве):
#   dist\Nota203-0.1.0-debug.apk
#
# Установка на подключённый по USB Android (отладка по USB включена):
#   adb install -r dist\Nota203-0.1.0-debug.apk

param(
    [string]$JdkPath = "",
    [string]$SdkPath = "",
    [switch]$Install
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$nota = Join-Path $root "mobile\nota"
$android = Join-Path $nota "android"
$dist = Join-Path $root "dist"

function Find-Jdk21 {
    param([string]$Preferred)
    $candidates = @()
    if ($Preferred) { $candidates += $Preferred }
    if ($env:JAVA_HOME) { $candidates += $env:JAVA_HOME }
    $candidates += (Join-Path $env:LOCALAPPDATA "Android\jdk-21")
    $candidates += (Get-ChildItem "C:\Program Files\Eclipse Adoptium" -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match "jdk-21" } | ForEach-Object { $_.FullName })
    foreach ($dir in $candidates) {
        if ($dir -and (Test-Path (Join-Path $dir "bin\java.exe"))) {
            $release = Join-Path $dir "release"
            if (-not (Test-Path $release)) { return $dir }
            $text = Get-Content $release -Raw
            if ($text -match 'JAVA_VERSION="(21|2[2-9])') { return $dir }
        }
    }
    throw "Не найден JDK 21. Установите Temurin 21 или передайте -JdkPath <папка JDK>."
}

function Find-AndroidSdk {
    param([string]$Preferred)
    $candidates = @()
    if ($Preferred) { $candidates += $Preferred }
    if ($env:ANDROID_HOME) { $candidates += $env:ANDROID_HOME }
    if ($env:ANDROID_SDK_ROOT) { $candidates += $env:ANDROID_SDK_ROOT }
    $candidates += (Join-Path $env:LOCALAPPDATA "Android\Sdk")
    foreach ($dir in $candidates) {
        if ($dir -and (Test-Path (Join-Path $dir "platforms"))) { return $dir }
    }
    throw "Не найден Android SDK. Установите platform-tools, platforms;android-37.0 и build-tools;37.0.0 или передайте -SdkPath <папка SDK>."
}

$jdk = Find-Jdk21 $JdkPath
$sdk = Find-AndroidSdk $SdkPath
$env:JAVA_HOME = $jdk
$env:ANDROID_HOME = $sdk
$env:ANDROID_SDK_ROOT = $sdk
$env:Path = (Join-Path $jdk "bin") + ";" + (Join-Path $sdk "platform-tools") + ";" + $env:Path

Write-Host "JDK: $jdk"
Write-Host "Android SDK: $sdk"

Push-Location $nota
try {
    npm run android:sync
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Push-Location $android
    try {
        & ".\gradlew.bat" assembleDebug --no-daemon
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    } finally {
        Pop-Location
    }

    $apk = Join-Path $android "app\build\outputs\apk\debug\app-debug.apk"
    if (-not (Test-Path $apk)) { throw "APK не найден: $apk" }
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    $target = Join-Path $dist "Nota203-0.1.0-debug.apk"
    Copy-Item -LiteralPath $apk -Destination $target -Force
    Write-Host "APK: $target ($([math]::Round((Get-Item $target).Length / 1MB, 1)) МБ)"

    if ($Install) {
        & adb install -r $target
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
} finally {
    Pop-Location
}
