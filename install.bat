@echo off
title Tweenline setup
if not exist "%~dp0setup\install.ps1" (
  echo Please extract the whole zip first: right-click it and choose Extract All.
  pause
  exit /b 1
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0setup\install.ps1"
if errorlevel 1 (
  echo.
  echo Setup did not finish. See install-log.txt in this folder.
  pause
)
