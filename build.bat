@echo off
setlocal
rem Build the release CLI from the repository root. Stop on the first failure.
cd /d "%~dp0"

echo Building Optive at %cd%
cargo build --locked --release --bin Optive
if errorlevel 1 exit /b %errorlevel%

echo Build completed successfully. Checking the produced binary...
set "OPTIVE_BIN=target\release\Optive.exe"
if defined CARGO_TARGET_DIR set "OPTIVE_BIN=%CARGO_TARGET_DIR%\release\Optive.exe"
"%OPTIVE_BIN%" --version
if errorlevel 1 exit /b %errorlevel%

echo Smoke check completed successfully.
endlocal
