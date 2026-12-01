@echo off
title GPU Translation Capacity Test
cd /d "%~dp0"
cargo run --release
echo.
pause
