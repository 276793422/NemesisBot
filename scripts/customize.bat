@echo off
REM NemesisBot customize build entry (single command, mode-driven).
REM
REM   scripts\customize.bat            configure (TUI) -> save on exit -> build -> copy
REM   scripts\customize.bat iot        load minimal-iot preset -> build minimal IoT
REM   scripts\customize.bat desktop    load desktop preset -> build
REM   scripts\customize.bat <preset>   load any preset -> build
REM   scripts\customize.bat config     configure (TUI) only, no build
REM   scripts\customize.bat build      build only (existing .config, or full default)
REM
REM Output copied to bin\bin_customize\nemesisbot.exe (matches bin\bin_windows etc).
setlocal enabledelayedexpansion

set "SCRIPT_DIR=%~dp0"
set "ROOT=%SCRIPT_DIR%.."
cd /d "%ROOT%"

set "MODE=%~1"
if "%MODE%"=="" set "MODE=__configure_build"

REM 1) Ensure the configurator binary exists
set "CFG=target\debug\nemesis-build-config.exe"
if not exist "%CFG%" (
    echo [customize] building configurator nemesis-build-config...
    cargo build -p nemesis-build-config
    if errorlevel 1 ( echo [customize] FAILED to build configurator & exit /b 1 )
)

REM 2) Mode dispatch (goto labels - avoid 'and' inside if-blocks)
if /I "%MODE%"=="config"            goto :do_configure
if /I "%MODE%"=="build"             goto :do_build
if /I "%MODE%"=="__configure_build" goto :do_configure_build
if /I "%MODE%"=="iot"               goto :do_iot
set "PRESET=%MODE%"
goto :do_preset_build

:do_iot
set "PRESET=minimal-iot"

:do_preset_build
echo [customize] mode: load preset '%PRESET%' then build
"%CFG%" --root "%ROOT%" load %PRESET%
if errorlevel 1 ( echo [customize] FAILED to load preset '%PRESET%' & exit /b 1 )
goto :do_build

:do_configure
echo [customize] mode: configure (TUI only)
"%CFG%" --root "%ROOT%"
exit /b %errorlevel%

:do_configure_build
echo [customize] mode: configure (TUI) then build
echo [customize] opening TUI - toggle with Space, press q to save and exit
"%CFG%" --root "%ROOT%"
if errorlevel 1 ( echo [customize] configurator exited with error & exit /b 1 )

:do_build
REM Fail-closed gate (BUG-20261130-091): a contradictory .config (depends/
REM conflicts violations) must abort before any artifact is generated - the
REM old flow ignored export failures (empty FEATS - wrong-shape binary,
REM cargo composite pulls overriding explicit "off", diverging web\.env).
REM has-config exit code 1 = no .config = normal full-default path.
"%CFG%" --root "%ROOT%" has-config
if not errorlevel 1 (
    "%CFG%" --root "%ROOT%" export --features >nul
    if errorlevel 1 (
        echo [customize] ERROR: .config validation failed - fix via TUI or 'nemesis-build-config check'
        exit /b 1
    )
)
call :build_frontend
if errorlevel 1 exit /b 1

"%CFG%" --root "%ROOT%" has-config
if errorlevel 1 (
    echo [customize] no .config - full default build, profile=release
    set "PROFILE=release"
    REM 编译期价目表内嵌（值随构建变化 → build.rs 必跑；失败快照兜底）
    set "NEMESIS_PRICES_REFRESH=customize_%RANDOM%%RANDOM%"
    cargo build --profile release -p nemesisbot
    if errorlevel 1 ( echo [customize] BUILD FAILED & exit /b 1 )
) else (
    REM BUG-20261213-021: capture exports through a temp file with an explicit
    REM exit-code check -- for /f swallows the inner command's exit code (a
    REM failed export = empty FEATS = cargo --features "" silently builds a
    REM wrong-shape binary). The bash twin is covered by set -e.
    call :capture_export FEATS --features
    if errorlevel 1 ( echo [customize] ERROR: features export failed - aborting to avoid a wrong-shape binary. & exit /b 1 )
    call :capture_export PROFILE --profile
    if errorlevel 1 ( echo [customize] ERROR: profile export failed. & exit /b 1 )
    echo [customize] customized build - profile=!PROFILE! features=[!FEATS!]
    set "NEMESIS_PRICES_REFRESH=customize_%RANDOM%%RANDOM%"
    cargo build --profile !PROFILE! -p nemesisbot --no-default-features --features "!FEATS!"
    if errorlevel 1 ( echo [customize] BUILD FAILED & exit /b 1 )
)

if not exist bin\bin_customize mkdir bin\bin_customize
if not exist "target\!PROFILE!\nemesisbot.exe" (
    echo [customize] WARN: target\!PROFILE!\nemesisbot.exe not found, skip copy
    exit /b 1
)
copy /y "target\!PROFILE!\nemesisbot.exe" "bin\bin_customize\nemesisbot.exe" >nul
echo [customize] DONE -^> bin\bin_customize\nemesisbot.exe
exit /b 0

REM ============ subroutine: build Vue frontend (self-contained) ============
REM Cleans stale Vite assets first (orphaned chunks get embedded into the
REM binary via include_dir!, bloating it ~2MB). Falls back to existing static/
REM if npm is unavailable -- WITHOUT cleaning, so we never embed a broken
REM (cleaned-but-not-rebuilt) frontend that would white-screen the Web UI.
:build_frontend
REM Generate web/.env (frontend feature gates) from .config; clear if no config
REM (no config = full default build => default-include all views).
"%CFG%" --root "%ROOT%" has-config
if errorlevel 1 (
    if exist "web\.env" del /q "web\.env"
) else (
    "%CFG%" export --frontend-env > "web\.env"
    REM BUG-20261130-101：export 非零 = fatal（091 契约「scripts treat nonzero
    REM as fatal」；bash 版由 set -e 天然落实，bat 版此前静默——失败时重定向
    REM 已把 web\.env 截成空文件 = 前端按默认包含全量视图，与裁剪二进制漂移
    REM （091 要防的 diverging frontend env 精确形态）。TOCTOU 防御臂：正常
    REM 流程上方 --features 闸已先拦同一矛盾配置，本臂兜窗口内改配置/IO 错误。
    if errorlevel 1 (
        echo [customize] ERROR: frontend env export failed - aborting to avoid feature-gate drift.
        exit /b 1
    )
)
if not exist "web\package.json" exit /b 0
echo [customize] building Vue frontend...
pushd web
call npm install --silent
if errorlevel 1 (
    popd
    echo [customize] WARN npm install failed - keeping existing static/ ^(NOT cleaning, to avoid white screen^).
    echo [customize]        Run scripts\build-windows.bat first for a fresh frontend.
    exit /b 0
)
echo [customize] cleaning stale Vite assets...
if exist "..\crates\nemesis-web\static\assets" rmdir /s /q "..\crates\nemesis-web\static\assets"
call npm run build
if errorlevel 1 (
    popd
    echo [customize] ERROR Vue build failed AFTER cleaning assets - aborting to avoid embedding a broken frontend ^(white screen^).
    exit /b 1
)
popd
echo [customize] OK Vue frontend built
exit /b 0

REM ============ subroutine: capture an export value (fatal on nonzero) ====
REM %1 = target variable name, %2 = export mode (--features / --profile).
REM Exit code = the export's own exit code (BUG-20261213-021: for /f drops
REM it). A legitimately empty value (all features off) stays empty.
:capture_export
set "CAP_TMP=%TEMP%\nb_customize_%RANDOM%%RANDOM%.tmp"
"%CFG%" --root "%ROOT%" export %2 > "!CAP_TMP!"
if errorlevel 1 ( del /q "!CAP_TMP!" >nul 2>&1 & exit /b 1 )
set "CAP_VAL="
set /p CAP_VAL=<"!CAP_TMP!"
del /q "!CAP_TMP!" >nul 2>&1
set "%1=!CAP_VAL!"
set "CAP_VAL="
exit /b 0
