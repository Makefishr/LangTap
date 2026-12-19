@echo off
setlocal
cd /d "%~dp0"
where cargo.exe >nul 2>&1
if errorlevel 1 set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
set "CARGO_DIR=%CARGO_HOME%"
if not defined CARGO_DIR set "CARGO_DIR=%USERPROFILE%\.cargo"
cargo build --release --locked --target x86_64-pc-windows-msvc ^
  --config "target.x86_64-pc-windows-msvc.rustflags=['-C', 'target-feature=+crt-static', '--remap-path-prefix=%USERPROFILE%=~', '--remap-path-prefix=%CARGO_DIR%=.cargo', '--remap-path-prefix=%CD%=.']" || exit /b 1
copy /y "target\x86_64-pc-windows-msvc\release\LangTap.exe" "LangTap.exe" >nul || exit /b 1
echo Built "%CD%\LangTap.exe"
