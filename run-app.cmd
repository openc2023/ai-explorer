@echo off
rem Launch AI Explorer without changing the machine execution policy.
rem Prefer a built exe; otherwise run the PowerShell script with a
rem process-scoped Bypass (only this process, no system change).
setlocal
cd /d "%~dp0"

set "RELEASE=%~dp0target\release\ai-explorer-desktop.exe"
if exist "%RELEASE%" (
  start "" "%RELEASE%"
  exit /b 0
)

set "DEBUG=%~dp0target\debug\ai-explorer-desktop.exe"
if exist "%DEBUG%" (
  start "" "%DEBUG%"
  exit /b 0
)

where powershell >nul 2>nul
if errorlevel 1 (
  echo PowerShell was not found. Build with cargo first.
  pause
  exit /b 1
)

powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\run.ps1"
if errorlevel 1 pause
endlocal
