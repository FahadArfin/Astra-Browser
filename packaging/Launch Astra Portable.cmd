@echo off
setlocal DisableDelayedExpansion
start "" "%~dp0astra.exe" --data-dir "%~dp0profile"
