@echo off
REM 签名验证体系 — 自动编译脚本（v4 迁移期：DLL 固化根锚 = 根证书 SHA-256 指纹）
REM 产物输出 dist\：nemesis_verify.dll（固化根锚 + server URL 127.0.0.1）/ revoke-server.exe /
REM                verify-loader.exe / exe-sign-tool.exe / keys.json / root_anchor.hex
REM 用法：scripts\build-sig-system.bat
setlocal enableextensions

set SERVER_URL=http://127.0.0.1:7878

echo === 1/5 build all (first pass, no anchor baked) ===
cargo build -p nemesis-verify -p revoke-server -p verify-loader -p exe-sign-tool
if errorlevel 1 (
    echo [FAIL] build all failed
    exit /b 1
)

echo.
echo === 2/5 gen-keys (keys.json + root_anchor.hex) ===
target\debug\verify-loader gen-keys keys.json
if errorlevel 1 (
    echo [FAIL] gen-keys failed
    exit /b 1
)

echo.
echo === 3/5 read root anchor (root_anchor.hex, S4-2: root cert SHA-256 fingerprint) ===
set /p ROOT_ANCHOR=<root_anchor.hex
echo root anchor: %ROOT_ANCHOR%

echo.
echo === 4/5 build DLL with anchor baked + server URL (%SERVER_URL%) ===
set NEMESIS_BUILD_ROOT_ANCHOR=%ROOT_ANCHOR%
set NEMESIS_BUILD_REVOCATION_URL=%SERVER_URL%
cargo build -p nemesis-verify
if errorlevel 1 (
    echo [FAIL] DLL anchor-baked build failed
    exit /b 1
)

echo.
echo === 5/5 copy artifacts to dist + generate start-server.bat ===
if exist dist rmdir /s /q dist
mkdir dist
copy /Y target\debug\nemesis_verify.dll dist\ >nul
copy /Y target\debug\revoke-server.exe dist\ >nul
copy /Y target\debug\verify-loader.exe dist\ >nul
copy /Y target\debug\exe-sign-tool.exe dist\ >nul
copy /Y keys.json dist\ >nul
copy /Y root_anchor.hex dist\ >nul
echo @echo off > dist\start-server.bat
echo REM start the signing server (DLL baked server = 127.0.0.1:7878) >> dist\start-server.bat
echo revoke-server --keys-file keys.json --bind 127.0.0.1:7878 --admin-token uat-token >> dist\start-server.bat
echo pause >> dist\start-server.bat

echo.
echo === Done ===
echo Artifacts in dist\:
echo   nemesis_verify.dll  baked anchor=%ROOT_ANCHOR% + server=%SERVER_URL%
echo   revoke-server.exe   run: revoke-server --keys-file keys.json --bind 127.0.0.1:7878 --admin-token ^<your-token^>
echo   verify-loader.exe   gen-keys / sign / verify / verify-self / view / verify-dll
echo   exe-sign-tool.exe   keygen / sign / verify
echo   keys.json + root_anchor.hex
exit /b 0
