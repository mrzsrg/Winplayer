@echo off
rem ============================================================
rem  WINPLAYER launcher (no console window, Vulkan->OpenGL fallback)
rem
rem  Double-clicking this file must NOT leave a terminal window
rem  open, so the script relaunches itself hidden (via PowerShell)
rem  and the visible console closes immediately.
rem
rem  It then runs winplayer.exe as usual (Vulkan). If that fails
rem  (non-zero exit code - e.g. an old/broken Vulkan driver kills
rem  the process before any window appears), it retries with the
rem  OpenGL backend (WP_BACKEND=gl).
rem
rem  NOTE: the exit-code check must be a string compare against 0.
rem  `if errorlevel N` in cmd uses SIGNED 32-bit comparison, and a
rem  crash code like 0xC0000005 arrives as -1073741819, which is
rem  "less than 1" - so `if not errorlevel 1` would wrongly treat
rem  a crash as success and skip the OpenGL retry.
rem ============================================================

if defined WINPLAYER_LAUNCHER_HIDDEN goto :run

rem First click: re-launch this script without a console window.
set "WINPLAYER_LAUNCHER_HIDDEN=1"
powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath '%~f0' -WindowStyle Hidden"
exit /b

:run
cd /d "%~dp0"

winplayer.exe
if "%errorlevel%"=="0" goto :eof

rem The normal launch failed (any non-zero code, including crash
rem codes like -1073741819 / 0xC0000005) - retry on OpenGL.
set WP_BACKEND=gl
winplayer.exe