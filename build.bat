@echo off
REM Ebot-r formal build script (ASCII only: cmd.exe parses .bat as GBK)
REM   build.bat         -> release build, exe copied to dist\Ebot-r.exe
REM   build.bat debug   -> debug build
REM   build.bat test    -> run all unit tests
setlocal
set "TC=C:\rust-gnu-ascii"
set "MINGW=C:\mingw64-portable\mingw64\bin"
set "TARGET=C:\efootball-dx-ascii"

if exist "%TC%\bin\cargo.exe" (
  set "CARGO=%TC%\bin\cargo.exe"
  set "PATH=%TC%\bin;%MINGW%;%PATH%"
  set "RUSTFLAGS=-L native=C:/cargo-libs-ascii"
) else (
  where cargo.exe >nul 2>nul
  if errorlevel 1 (
    echo [ERROR] cargo.exe not found in %TC%\bin or PATH.
    exit /b 1
  )
  set "CARGO=cargo.exe"
  for /f "delims=" %%S in ('rustc --print sysroot') do set "SYSROOT=%%S"
  if defined SYSROOT set "PATH=%SYSROOT%\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;%PATH%"
  set "TARGET=%LOCALAPPDATA%\EfootballBeta\target"
)

set "CARGO_TARGET_DIR=%TARGET%"

cd /d "%~dp0"

if /i "%~1"=="test" (
  echo [1/1] cargo test --workspace
  call "%CARGO%" test --manifest-path Cargo.toml --workspace
  exit /b %ERRORLEVEL%
)

set "PROFILE=release"
if /i "%~1"=="debug" set "PROFILE=debug"

echo [1/2] cargo build %PROFILE%
call "%CARGO%" build --manifest-path Cargo.toml -p bot-console --profile %PROFILE%
if errorlevel 1 exit /b 1

echo [2/2] copy to dist\Ebot-r.exe
if not exist dist mkdir dist
copy /y "%TARGET%\%PROFILE%\bot-console.exe" "dist\Ebot-r.exe" >nul
if errorlevel 1 exit /b 1

for %%F in ("dist\Ebot-r.exe") do echo     %%~fF  %%~zF bytes
echo.
echo Done. Run dist\Ebot-r.exe
endlocal
