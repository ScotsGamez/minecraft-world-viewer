@echo off
cd /d "%~dp0"
if exist "minecraft-world-viewer.exe" (
    minecraft-world-viewer.exe %*
) else if exist "target\release\minecraft-world-viewer.exe" (
    target\release\minecraft-world-viewer.exe %*
) else (
    cargo run --release -- %*
)
pause
