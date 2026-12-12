//! Basic memory system tests — ST level.
//!
//! These tests use real bot processes (nemesisbot.exe + testaiserver.exe)
//! but do NOT require the ONNX plugin DLL.
//!
//! Run with: cargo test -p memory-test --test memory_basic_st

use anyhow::Result;
use test_harness::*;

use memory_test::*;

// ST (end-to-end) test — requires external binaries + runtime setup
// (nemesisbot.exe + testaiserver.exe + free ports + timing). These are
// inherently flaky in the default `cargo test` run; ignored by default.
// Run with: cargo test -p memory-test --test memory_basic_st -- --ignored
#[ignore]
#[tokio::test]
async fn st_bot_basic_memory_startup() -> Result<()> {
    let _serial = ST_TEST_LOCK.lock().await; // BUG-20261212-085：套件级串行（固定端口族）
    let nemesisbot_bin = resolve_nemesisbot_bin()?;
    let ai_bin = resolve_ai_server_bin()?;

    // Setup workspace
    let ws = setup_basic_workspace(&nemesisbot_bin).await?;

    // Start AI server
    let _ai = start_ai_server(&ai_bin, ws.path()).await?;

    // Start gateway
    let _gw = start_gateway_and_wait(&nemesisbot_bin, ws.path()).await?;

    // Verify bot is responsive via health check
    let client = http_client();
    let resp = client
        .get(format!("http://127.0.0.1:{}/health", HEALTH_PORT))
        .send()
        .await?;
    assert!(resp.status().is_success());

    println!("[ST] Basic memory startup — PASS");
    Ok(())
}

// ST (end-to-end) test — requires external binaries (see st_bot_basic_memory_startup).
// Ignored by default; run with: cargo test -p memory-test --test memory_basic_st -- --ignored
#[ignore]
#[tokio::test]
async fn st_bot_enhanced_memory_local_tier() -> Result<()> {
    let _serial = ST_TEST_LOCK.lock().await; // BUG-20261212-085：套件级串行（固定端口族）
    let nemesisbot_bin = resolve_nemesisbot_bin()?;
    let ai_bin = resolve_ai_server_bin()?;

    let ws = setup_basic_workspace(&nemesisbot_bin).await?;

    // Configure enhanced memory (enabled, but no plugin → auto-disables, basic memory)
    // NOTE: Don't enable main memory switch — this test verifies bot starts with
    // enhanced memory config present but memory disabled in main config.
    // Plugin DLL exists at target/release/plugins/ so enabling would trigger
    // model download (reqwest::blocking in async context → panic).
    write_enhanced_memory_config(&ws, r#"{"enabled": true}"#)?;

    let _ai = start_ai_server(&ai_bin, ws.path()).await?;
    let _gw = start_gateway_and_wait(&nemesisbot_bin, ws.path()).await?;

    // Verify bot starts and is responsive
    let client = http_client();
    let resp = client
        .get(format!("http://127.0.0.1:{}/health", HEALTH_PORT))
        .send()
        .await?;
    assert!(resp.status().is_success());

    println!("[ST] Enhanced memory local tier — PASS");
    Ok(())
}

// ST (end-to-end) test — requires external binaries built out-of-band:
//   nemesisbot.exe (cargo build --release -p nemesisbot) + testaiserver.exe (Go).
// Ignored by default so `cargo test` stays green without these artifacts.
// Run manually after setup: cargo test -p memory-test --test memory_basic_st -- --ignored
#[ignore]
#[tokio::test]
async fn st_bot_memory_store_via_ws() -> Result<()> {
    let _serial = ST_TEST_LOCK.lock().await; // BUG-20261212-085：套件级串行（固定端口族）
    let nemesisbot_bin = resolve_nemesisbot_bin()?;
    let ai_bin = resolve_ai_server_bin()?;

    let ws = setup_basic_workspace(&nemesisbot_bin).await?;
    enable_main_memory_switch(&ws)?;
    let _ai = start_ai_server(&ai_bin, ws.path()).await?;
    let _gw = start_gateway_and_wait(&nemesisbot_bin, ws.path()).await?;

    // memory_store passes the memory approval gate (BUG-20261203-023) —
    // auto-approve cards so the tool doesn't burn the 30s human-decision
    // window inside this test's 30s reply budget.
    let _approver = spawn_auto_approver(WS_PORT, AUTH_TOKEN, 120);

    // Connect via WebSocket（WebServer 口 = set_gateway_port 钉的 WEB_PORT）
    let mut stream = ws_connect(WS_PORT, AUTH_TOKEN).await?;

    // Send a message that triggers memory_store via testai-6.0
    let response = ws_send_and_recv(&mut stream, "记住：测试数据存储", 30).await?;

    // The bot should respond (either with tool result or confirmation)
    assert!(
        !response.is_empty(),
        "Bot should respond to memory store command"
    );

    // UTF-8 安全截断：字节索引可能落在多字节字符中间，退到字符边界。
    let preview_end = {
        let mut n = response.len().min(100);
        while n > 0 && !response.is_char_boundary(n) {
            n -= 1;
        }
        n
    };
    println!(
        "[ST] Memory store via WS — PASS (response: {})",
        &response[..preview_end]
    );
    Ok(())
}

// ST (end-to-end) test — requires external binaries (see st_bot_memory_store_via_ws):
//   nemesisbot.exe + testaiserver.exe. Ignored by default;
// run with: cargo test -p memory-test --test memory_basic_st -- --ignored
#[ignore]
#[tokio::test]
async fn st_bot_memory_search_via_ws() -> Result<()> {
    let _serial = ST_TEST_LOCK.lock().await; // BUG-20261212-085：套件级串行（固定端口族）
    let nemesisbot_bin = resolve_nemesisbot_bin()?;
    let ai_bin = resolve_ai_server_bin()?;

    let ws = setup_basic_workspace(&nemesisbot_bin).await?;
    enable_main_memory_switch(&ws)?;
    let _ai = start_ai_server(&ai_bin, ws.path()).await?;
    let _gw = start_gateway_and_wait(&nemesisbot_bin, ws.path()).await?;

    // The store half of this test passes the memory approval gate
    // (BUG-20261203-023) — auto-approve so it doesn't burn the 30s window.
    let _approver = spawn_auto_approver(WS_PORT, AUTH_TOKEN, 120);

    // Connect via WebSocket（WebServer 口 = set_gateway_port 钉的 WEB_PORT）
    let mut stream = ws_connect(WS_PORT, AUTH_TOKEN).await?;

    // First store something
    let _store_resp = ws_send_and_recv(&mut stream, "记住：猫是哺乳动物", 30).await?;

    // Then search for it
    let search_resp = ws_send_and_recv(&mut stream, "关于 猫 你知道什么", 30).await?;

    assert!(
        !search_resp.is_empty(),
        "Bot should respond to memory search command"
    );
    assert!(
        search_resp.contains("猫"),
        "Search response should contain the stored keyword '猫', got: {}",
        // 失败诊断预览走 chars（BUG-20261113-132 横向同族）：内容本身就是
        // 中文记忆文本，字节切片在诊断路径上再 panic 会吞掉真实断言失败。
        search_resp.chars().take(200).collect::<String>()
    );

    println!("[ST] Memory search via WS — PASS");
    Ok(())
}

// ST (end-to-end) test — requires external binaries (see st_bot_basic_memory_startup).
// Ignored by default; run with: cargo test -p memory-test --test memory_basic_st -- --ignored
#[ignore]
#[tokio::test]
async fn st_bot_invalid_config_fallback() -> Result<()> {
    let _serial = ST_TEST_LOCK.lock().await; // BUG-20261212-085：套件级串行（固定端口族）
    let nemesisbot_bin = resolve_nemesisbot_bin()?;
    let ai_bin = resolve_ai_server_bin()?;

    let ws = setup_basic_workspace(&nemesisbot_bin).await?;

    // Write corrupted config (main memory switch stays false)
    write_enhanced_memory_config(&ws, "THIS IS NOT VALID JSON!!!")?;

    let _ai = start_ai_server(&ai_bin, ws.path()).await?;
    let _gw = start_gateway_and_wait(&nemesisbot_bin, ws.path()).await?;

    // Bot should still start (falling back to basic memory)
    let client = http_client();
    let resp = client
        .get(format!("http://127.0.0.1:{}/health", HEALTH_PORT))
        .send()
        .await?;
    assert!(resp.status().is_success());

    println!("[ST] Invalid config fallback — PASS");
    Ok(())
}
