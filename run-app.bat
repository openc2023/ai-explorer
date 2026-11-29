@echo off
rem 双击启动 AI Explorer（release 版）。
rem 如果还没构建过 release，请先运行 scripts\run.ps1 走开发版。
setlocal
set EXE=%~dp0target\release\ai-explorer-desktop.exe
if exist "%EXE%" (
  start "" "%EXE%"
) else (
  echo 未找到 release 版本：%EXE%
  echo.
  echo 先构建一次：
  echo   scripts\run.ps1
  pause
)
endlocal
