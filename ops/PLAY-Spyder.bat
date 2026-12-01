@echo off
title Spyder - GTA6 (Step A shadow exam armed)
echo Launching via victory-slam.ps1 (play + all --set switches, VICTORY_XLATE=1)...
echo Close this window only after the game exits.
echo.
powershell -ExecutionPolicy Bypass -File "%~dp0victory-slam.ps1"
echo.
echo Launcher finished (exit code %ERRORLEVEL%).
pause
