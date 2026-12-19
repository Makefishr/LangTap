@echo off
setlocal
cd /d "%~dp0"
where cargo.exe >nul 2>&1
if errorlevel 1 set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
cargo build --release --locked --target x86_64-pc-windows-msvc || exit /b 1
copy /y "target\x86_64-pc-windows-msvc\release\MacStyleIME.exe" "MacStyleIME.exe" >nul || exit /b 1
echo Built "%CD%\MacStyleIME.exe"
