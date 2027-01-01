@echo off
setlocal
pushd "%~dp0"

echo Building vibekey (release)...
cargo build --release
if errorlevel 1 goto :build_failed

echo Starting vibekey daemon...
"target\release\vibekey.exe" run %*
set "EXIT_CODE=%ERRORLEVEL%"
popd
exit /b %EXIT_CODE%

:build_failed
set "EXIT_CODE=%ERRORLEVEL%"
echo Build failed with exit code %EXIT_CODE%.
popd
exit /b %EXIT_CODE%
