@echo off
rem ============================================================
rem  打包：独立桌宠（standalone）
rem  产出 dist\desktop-pet-v<版本>-standalone\ 与同名 .zip
rem  内容：desktop-pet.exe（双击即桌宠）+ README.md
rem ============================================================
cd /d "%~dp0"

echo [1/4] 读取版本号...
set "VER="
for /f "tokens=2 delims==" %%v in ('findstr /b /c:"version" Cargo.toml') do set "VER=%%v"
if not defined VER (
    echo 错误：未能从 Cargo.toml 读取版本号
    goto :fail
)
set "VER=%VER:"=%"
set "VER=%VER: =%"
echo     版本 v%VER%

echo [2/4] cargo build --release ...
cargo build --release
if errorlevel 1 (
    echo 错误：构建失败
    goto :fail
)

set "PKG=desktop-pet-v%VER%-standalone"
set "OUT=dist\%PKG%"

echo [3/4] 组装 %OUT% ...
if exist "%OUT%" rmdir /s /q "%OUT%"
if exist "dist\%PKG%.zip" del /q "dist\%PKG%.zip"
if not exist dist mkdir dist
mkdir "%OUT%"
copy /y "..\target\release\desktop-pet.exe" "%OUT%" >nul
copy /y "README.md" "%OUT%" >nul
if errorlevel 1 (
    echo 错误：拷贝文件失败
    goto :fail
)

echo [4/4] 压缩 zip ...
powershell -NoProfile -ExecutionPolicy Bypass -Command "Compress-Archive -Path '%OUT%' -DestinationPath 'dist\%PKG%.zip' -Force"
if errorlevel 1 (
    echo 错误：压缩失败
    goto :fail
)

echo.
echo ==================== 打包完成 ====================
dir /b "%OUT%"
for %%f in ("dist\%PKG%.zip") do echo 压缩包: %%~ff  (%%~zf 字节)
echo 解压后双击 desktop-pet.exe 即可运行（纯桌宠模式）。
echo 要 MCP+Skill 包（给 AI Agent 用）请运行 package_mcp.bat。
echo ==================================================
pause
exit /b 0

:fail
echo.
echo ==================== 打包失败 ====================
pause
exit /b 1
