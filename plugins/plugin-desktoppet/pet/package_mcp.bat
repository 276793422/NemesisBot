@echo off
rem ============================================================
rem  打包：MCP + Skill（给 AI Agent 用）
rem  产出 dist\desktop-pet-v<版本>-mcp\ 与同名 .zip
rem  内容：desktop-pet.exe（--mcp 启动）+ desktop_pet.dll(FFI)
rem        + SKILL.md（Agent 手册）+ INTEGRATION.md（完整协议）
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

set "PKG=desktop-pet-v%VER%-mcp"
set "OUT=dist\%PKG%"

echo [3/4] 组装 %OUT% ...
if exist "%OUT%" rmdir /s /q "%OUT%"
if exist "dist\%PKG%.zip" del /q "dist\%PKG%.zip"
if not exist dist mkdir dist
mkdir "%OUT%"
copy /y "..\target\release\desktop-pet.exe" "%OUT%" >nul
copy /y "..\target\release\desktop_pet.dll" "%OUT%" >nul
copy /y "SKILL.md" "%OUT%" >nul
copy /y "INTEGRATION.md" "%OUT%" >nul
if errorlevel 1 (
    echo 错误：拷贝文件失败（SKILL.md / INTEGRATION.md 缺失？）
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
echo 解压后在目标机器运行:
echo     .\desktop-pet.exe --mcp          桌宠+MCP 监听 0.0.0.0:8808
echo Agent 接入方法见包内 SKILL.md（Claude Code:
echo     claude mcp add --transport http desktop-pet http://127.0.0.1:8808/mcp ）
echo ==================================================
pause
exit /b 0

:fail
echo.
echo ==================== 打包失败 ====================
pause
exit /b 1
