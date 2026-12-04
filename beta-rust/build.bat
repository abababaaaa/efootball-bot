@echo off
REM beta-rust build script (ASCII only: cmd.exe parses .bat as GBK)
REM   build.bat         -> release build, exe copied to dist\PitchConsole.exe
REM   build.bat debug   -> debug build
REM   build.bat test    -> run all unit tests
setlocal
set "TC=C:\rust-gnu-ascii"
set "MINGW=C:\mingw64-portable\mingw64\bin"
set "TARGET=C:\efootball-dx-ascii"

if not exist "%TC%\bin\cargo.exe" (
  echo [ERROR] ASCII toolchain not found: %TC%\bin\cargo.exe
  echo See docs\RUST_UI_BUILD_ENV.md
  exit /b 1
)

set "PATH=%TC%\bin;%MINGW%;%PATH%"
set "RUSTFLAGS=-L native=C:/cargo-libs-ascii"
set "CARGO_TARGET_DIR=%TARGET%"

cd /d "%~dp0"

if /i "%~1"=="test" (
  echo [1/1] cargo test --workspace
  call "%TC%\bin\cargo.exe" test --manifest-path Cargo.toml --workspace
  exit /b %ERRORLEVEL%
)

set "PROFILE=release"
if /i "%~1"=="debug" set "PROFILE=debug"

echo [1/2] cargo build %PROFILE%
call "%TC%\bin\cargo.exe" build --manifest-path Cargo.toml --workspace --profile %PROFILE%
if errorlevel 1 exit /b 1

echo [2/2] copy to dist\PitchConsole.exe
if not exist dist mkdir dist
copy /y "%TARGET%\%PROFILE%\bot-console.exe" "dist\PitchConsole.exe" >nul
if errorlevel 1 exit /b 1

for %%F in ("dist\PitchConsole.exe") do echo     %%~fF  %%~zF bytes
echo.
echo Done. Run dist\PitchConsole.exe
endlocal
