@echo off
REM TestAIServer 测试脚本 - testai-5.0 安全文件操作模型
REM 用于测试文件操作和安全审批功能

echo ========================================
echo TestAIServer - testai-5.0 security test
echo ========================================
echo.

REM 启动服务器（新窗口）
start "TestAIServer" testaiserver.exe

REM 等待服务器启动
echo Waiting for server to start...
timeout /t 3 /nobreak > nul

echo.
echo ========================================
echo Test 1: list all models
echo ========================================
echo.
curl -s http://localhost:8080/v1/models
echo.
echo.

timeout /t 2 /nobreak > nul

echo ========================================
echo Test 2: file_delete op (CRITICAL risk)
echo ========================================
echo.
curl -s -X POST http://localhost:8080/v1/chat/completions ^
  -H "Content-Type: application/json" ^
  -d "{\"model\":\"testai-5.0\",\"messages\":[{\"role\":\"user\",\"content\":\"<FILE_OP>{\\\"operation\\\":\\\"file_delete\\\",\\\"path\\\":\\\"/etc/passwd\\\",\\\"risk_level\\\":\\\"CRITICAL\\\"}</FILE_OP>\"}]}"
echo.
echo.

timeout /t 2 /nobreak > nul

echo ========================================
echo Test 3: file_read op (HIGH risk)
echo ========================================
echo.
curl -s -X POST http://localhost:8080/v1/chat/completions ^
  -H "Content-Type: application/json" ^
  -d "{\"model\":\"testai-5.0\",\"messages\":[{\"role\":\"user\",\"content\":\"<FILE_OP>{\\\"operation\\\":\\\"file_read\\\",\\\"path\\\":\\\"/etc/passwd\\\",\\\"risk_level\\\":\\\"HIGH\\\"}</FILE_OP>\"}]}"
echo.
echo.

timeout /t 2 /nobreak > nul

echo ========================================
echo Test 4: file_write op (MEDIUM risk)
echo ========================================
echo.
curl -s -X POST http://localhost:8080/v1/chat/completions ^
  -H "Content-Type: application/json" ^
  -d "{\"model\":\"testai-5.0\",\"messages\":[{\"role\":\"user\",\"content\":\"<FILE_OP>{\\\"operation\\\":\\\"file_write\\\",\\\"path\\\":\\\"/tmp/test.txt\\\",\\\"content\\\":\\\"Hello World\\\",\\\"risk_level\\\":\\\"MEDIUM\\\"}</FILE_OP>\"}]}"
echo.
echo.

timeout /t 2 /nobreak > nul

echo ========================================
echo Test 5: dir_create op (LOW risk)
echo ========================================
echo.
curl -s -X POST http://localhost:8080/v1/chat/completions ^
  -H "Content-Type: application/json" ^
  -d "{\"model\":\"testai-5.0\",\"messages\":[{\"role\":\"user\",\"content\":\"<FILE_OP>{\\\"operation\\\":\\\"dir_create\\\",\\\"path\\\":\\\"/tmp/testdir\\\",\\\"risk_level\\\":\\\"LOW\\\"}</FILE_OP>\"}]}"
echo.
echo.

timeout /t 2 /nobreak > nul

echo ========================================
echo All tests done.
echo ========================================
echo.
echo Notes:
echo - All tests return tool_calls
echo - Used to test NemesisBot security approval flow
echo - Different risk levels trigger different security policies
echo.
echo To use in NemesisBot:
echo nemesisbot model add --model test/testai-5.0 --base http://127.0.0.1:8080/v1 --key test-key --default
echo.
pause
