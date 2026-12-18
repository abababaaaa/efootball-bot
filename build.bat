@echo off
REM Ebot-r formal build script (ASCII only: cmd.exe parses .bat as GBK)
REM   build.bat         -> release build, exe copied to dist\Ebot-r.exe
REM   build.bat debug   -> debug build
REM   build.bat test    -> run all unit tests
REM   build.bat test replay -> run labeled screenshot suite (EBOT_REPLAY_DIR)
setlocal
cd /d "%~dp0"
set "CARGO_TARGET_DIR=%LOCALAPPDATA%\EfootballBeta\target-msvc"
set "CARGO_INCREMENTAL=1"
set "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld.exe"
if /i "%~1"=="test" goto tests
set "PROFILE=release"
if /i "%~1"=="debug" set "PROFILE=dev"
cargo build -p bot-console --profile %PROFILE%
if errorlevel 1 exit /b 1
if "%PROFILE%"=="dev" exit /b 0
if not exist dist mkdir dist
if exist "dist\Ebot-r.exe.old" del /f /q "dist\Ebot-r.exe.old" >nul 2>&1
copy /y "%CARGO_TARGET_DIR%\release\bot-console.exe" "dist\Ebot-r.exe" >nul 2>&1
if errorlevel 1 (
    if not exist "dist\_old" mkdir "dist\_old"
    move /y "dist\Ebot-r.exe" "dist\Ebot-r.exe.old" >nul 2>&1
    if errorlevel 1 move /y "dist\Ebot-r.exe" "dist\_old\Ebot-r-running-%RANDOM%.exe" >nul 2>&1
    copy /y "%CARGO_TARGET_DIR%\release\bot-console.exe" "dist\Ebot-r.exe" >nul
)
exit /b %ERRORLEVEL%

:tests
if /i "%~2"=="cache" goto cache
if /i "%~2"=="replay" goto replay
cargo test --workspace
exit /b %ERRORLEVEL%

:cache
cargo test -p bot-console --bin bot-console -- --ignored --exact ort_ocr::cache_replay --nocapture
exit /b %ERRORLEVEL%

:replay
cargo test -p bot-console --bin bot-console -- --ignored --exact real_io::tests::curated_frames --nocapture
exit /b %ERRORLEVEL%
