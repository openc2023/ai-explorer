@echo off
rem Compatibility launcher: delegates to run-app.cmd so an unsigned
rem PowerShell script does not need a machine-wide policy change.
call "%~dp0run-app.cmd" %*
