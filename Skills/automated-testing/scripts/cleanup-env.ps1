#
# cleanup-env.ps1 - NemesisBot Rust 项目测试环境清理脚本 (PowerShell)
#
# 功能：
#   1. 停止 nemesisbot.exe（通过进程名）
#   2. 停止 testaiserver.exe（通过进程名）
#   3. 等待文件释放
#
# 注意：
#   - 不删除 test-tools/autotest/ 目录（由 AI 负责）
#
# 使用方法：
#   .\Skills\automated-testing\scripts\cleanup-env.ps1
#
# 输出格式：
#   CLEANUP_START
#   CLEANUP_SUCCESS/CLEANUP_FAILURE
#

[CmdletBinding()]
param()

$ErrorActionPreference = "Continue"

Write-Host "CLEANUP_START"

# 获取项目根目录
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$ProjectRoot = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $ScriptDir))

Set-Location $ProjectRoot

# === 1. 停止 NemesisBot ===

Write-Host "Stopping NemesisBot..."

# 尝试通过 PID 文件停止
if (Test-Path "test-tools\autotest\nemesisbot.pid") {
    $nemesisPid = Get-Content "test-tools\autotest\nemesisbot.pid"
    $process = Get-Process -Id $nemesisPid -ErrorAction SilentlyContinue
    if ($process) {
        Write-Host "Stopping NemesisBot (PID: $nemesisPid)..."
        Stop-Process -Id $nemesisPid -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -Path "test-tools\autotest\nemesisbot.pid" -Force -ErrorAction SilentlyContinue
}

# 路径限定兜底停止（BUG-20261129-058 同族；BUG-20261203-043 补 ps1 孪生漏网）：
# 不映像名全杀——共享开发机上其他 checkout 可能常驻同名活进程（如相邻
# C:\AI\NemesisBot_Rust_2），只清可执行路径位于本 checkout（cwd）下的实例。
# StartsWith 带 `\` 组件边界：裸 <root>* 前缀串会误匹配相邻 checkout；
# 空 ExecutablePath（权限/竞态）豁免不杀（058 三态语义）。
Get-CimInstance Win32_Process -Filter "Name='nemesisbot.exe'" |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith((Get-Location).Path + '\', [StringComparison]::OrdinalIgnoreCase) } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }

# === 2. 停止 TestAIServer ===

Write-Host "Stopping TestAIServer..."

# 尝试通过 PID 文件停止
if (Test-Path "test-tools\autotest\testaiserver.pid") {
    $testaiPid = Get-Content "test-tools\autotest\testaiserver.pid"
    $process = Get-Process -Id $testaiPid -ErrorAction SilentlyContinue
    if ($process) {
        Write-Host "Stopping TestAIServer (PID: $testaiPid)..."
        Stop-Process -Id $testaiPid -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -Path "test-tools\autotest\testaiserver.pid" -Force -ErrorAction SilentlyContinue
}

# 路径限定兜底停止（BUG-20261129-058 同族；BUG-20261203-043 补 ps1 孪生漏网，
# 同 nemesisbot 臂语义）
Get-CimInstance Win32_Process -Filter "Name='testaiserver.exe'" |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith((Get-Location).Path + '\', [StringComparison]::OrdinalIgnoreCase) } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }

# === 3. 等待文件释放 ===

Write-Host "Waiting for file handles to be released..."
Start-Sleep -Seconds 3

# === 4. 验证清理结果 ===

$nemesisRunning = Get-Process -Name "nemesisbot" -ErrorAction SilentlyContinue
$testaiRunning = Get-Process -Name "testaiserver" -ErrorAction SilentlyContinue

if ($nemesisRunning -or $testaiRunning) {
    Write-Host "WARNING: Some processes may still be running"
} else {
    Write-Host "All processes stopped successfully"
}

Write-Host "CLEANUP_SUCCESS"
Write-Host ""
Write-Host "Environment cleanup completed!"
Write-Host "Note: test-tools\autotest\ directory was not removed (AI should handle this)"

exit 0
