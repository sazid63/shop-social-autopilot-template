@echo off
REM Runs a command of the app and shows its answer in this window.
REM Examples:   sma.bat check-keys     sma.bat login pinterest beauty     sma.bat slots
REM (The pipe below is what makes the answer visible for this windowless program.)
cd /d "%~dp0"
if exist "target\release\social-media-automation.exe" (set EXE=target\release\social-media-automation.exe) else (set EXE=target\debug\social-media-automation.exe)
"%EXE%" --cli %* 2>&1 | findstr "^"
