@echo off
chcp 65001 >nul
rem Foreground watcher: keep this window open; press Ctrl+C to stop.
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File "%~dp0WeChatPopout.ps1" %*
if errorlevel 1 pause
