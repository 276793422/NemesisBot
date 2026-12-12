//! Memory system test helpers.
//!
//! Shared utilities for ST (system tests) that drive real bot processes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use test_harness::*;

/// ST 套件级串行锁（BUG-20261212-085）：本套件所有测试共用固定端口
///（TestAIServer 37105 + gateway WEB/HEALTH 固定对），`start_ai_server`/
/// `start_gateway_and_wait` 的 cleanup_ports 会互杀并行兄弟测试的监听
/// 进程 + bind 竞态——cargo test 默认并行调用下结构性不可跑（实录：
/// 5 测试 2 过 3 败，败因全为 bind failure/中途被杀）。全部测试体首行
/// 取本锁全 body 串行（background_registry TEST_LOCK 同款纪律）。
pub static ST_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Resolve the plugin DLL path (relative to project root).
pub fn resolve_plugin_dll() -> Result<PathBuf> {
    let root = resolve_project_root()?;
    let dll = root.join("target/release/plugins/plugin_onnx.dll");
    if dll.exists() {
        return Ok(dll);
    }
    let dll = root.join("target/debug/plugins/plugin_onnx.dll");
    if dll.exists() {
        return Ok(dll);
    }
    bail!("plugin_onnx.dll not found in target/release/plugins or target/debug/plugins")
}

/// Resolve model directory containing model.onnx + tokenizer.json.
/// Searches: test-data/memory-e2e/, crates/nemesis-memory/models/all-MiniLM-L6-v2/
pub fn resolve_model_dir() -> Result<PathBuf> {
    let root = resolve_project_root()?;
    // Preferred: test-data/memory-e2e/ (has model.onnx at root level)
    let alt = root.join("test-data").join("memory-e2e");
    if alt.join("model.onnx").exists() && alt.join("tokenizer.json").exists() {
        return Ok(alt);
    }
    // Also check: crates/nemesis-memory/models/all-MiniLM-L6-v2/
    let model_dir = root
        .join("crates")
        .join("nemesis-memory")
        .join("models")
        .join("all-MiniLM-L6-v2");
    if model_dir.join("model.onnx").exists() && model_dir.join("tokenizer.json").exists() {
        return Ok(model_dir);
    }
    bail!(
        "model.onnx + tokenizer.json not found in test-data/memory-e2e/ or crates/nemesis-memory/models/all-MiniLM-L6-v2/"
    )
}

/// Copy embedding model files to workspace config dir so the plugin can find them.
/// Copies: model.onnx, tokenizer.json
pub fn copy_model_files_to_workspace(workspace: &TestWorkspace) -> Result<()> {
    let model_src = resolve_model_dir()?;
    let config_dir = workspace.home().join("workspace").join("config");
    std::fs::create_dir_all(&config_dir)?;

    // Copy model.onnx and tokenizer.json
    std::fs::copy(model_src.join("model.onnx"), config_dir.join("model.onnx"))
        .context("copying model.onnx")?;
    std::fs::copy(
        model_src.join("tokenizer.json"),
        config_dir.join("tokenizer.json"),
    )
    .context("copying tokenizer.json")?;
    Ok(())
}

/// Write a config.enhanced_memory.json to the workspace.
pub fn write_enhanced_memory_config(workspace: &TestWorkspace, json: &str) -> Result<()> {
    let config_dir = workspace.home().join("workspace").join("config");
    std::fs::create_dir_all(&config_dir)?;
    let path = config_dir.join("config.enhanced_memory.json");
    std::fs::write(&path, json)?;
    Ok(())
}

/// Enable the main memory switch in config.json.
/// The gateway checks config.json: memory.enabled before creating MemoryManager.
pub fn enable_main_memory_switch(workspace: &TestWorkspace) -> Result<()> {
    let cfg_path = workspace.config_path();
    let content = std::fs::read_to_string(&cfg_path).context("reading config.json")?;
    let mut cfg: serde_json::Value = serde_json::from_str(&content)?;
    if let Some(mem) = cfg.get_mut("memory")
        && let Some(obj) = mem.as_object_mut()
    {
        obj.insert("enabled".into(), serde_json::Value::Bool(true));
    }
    let json = serde_json::to_string_pretty(&cfg)?;
    std::fs::write(&cfg_path, json)?;
    Ok(())
}

/// Set up a basic workspace for memory testing:
/// 1. Create TestWorkspace
/// 2. Run `onboard default --local`
/// 3. Add test AI model
pub async fn setup_basic_workspace(nemesisbot_bin: &Path) -> Result<TestWorkspace> {
    // BUG-20261210-033：测试作用域用 new_internal，套件级 Drop 是异常观测点。
    let ws = TestWorkspace::new_internal()?;

    // Initialize workspace
    let output = ws.run_cli(nemesisbot_bin, &["onboard", "default"]).await;
    if !output.success() {
        bail!("onboard default failed: {}", output.stderr);
    }

    // Add test model (base 端口与 start_ai_server 的 spawn 端口同锚 ai_server_port())
    let output = ws
        .run_cli(
            nemesisbot_bin,
            &[
                "model",
                "add",
                "--model",
                "test/testai-6.0",
                "--base",
                &format!("http://127.0.0.1:{}/v1", ai_server_port()), // BUG-20261203-020 此前裸 8080
                "--key",
                "test-key",
                "--default",
            ],
        )
        .await;
    if !output.success() {
        bail!("model add failed: {}", output.stderr);
    }

    Ok(ws)
}

/// Start the TestAIServer and return a ManagedProcess.
pub async fn start_ai_server(ai_bin: &Path, cwd: &Path) -> Result<ManagedProcess> {
    cleanup_ports(&[ai_server_port()]);
    // BUG-20261203-020 显式传端口（与 model add 同锚 ai_server_port()；此前裸启动依赖 Go 默认 8080）
    ManagedProcess::spawn(
        "AI Server",
        ai_bin,
        &["--port", &ai_server_port().to_string()],
        cwd,
    )
}

/// Pin the gateway ports before spawn:
/// - `gateway.port` → HEALTH_PORT（HealthServer，仅 /health；默认 18790 是
///   本机 ghost-socket 口必须避开）
/// - `channels.web.port` → WEB_PORT（WebServer，/ws + 全部 API + dashboard；
///   模板默认 49000——BUG-20261203-021 漏钉此键时 WS 全落 49000 拒连/404）
///
/// poller（health 探针）与 WS 客户端各自锚定同一 server 的端口，不漂移。
pub fn set_gateway_port(cwd: &Path) -> Result<()> {
    let cfg_path = cwd.join(".nemesisbot").join("config.json");
    let content = std::fs::read_to_string(&cfg_path).context("reading config.json")?;
    let mut cfg: serde_json::Value = serde_json::from_str(&content)?;
    cfg["gateway"]["port"] = serde_json::Value::from(HEALTH_PORT as i64);
    cfg["channels"]["web"]["port"] = serde_json::Value::from(WEB_PORT as i64);
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg)?)?;
    Ok(())
}

/// Start the Gateway and wait for it to become healthy.
pub async fn start_gateway_and_wait(nemesisbot_bin: &Path, cwd: &Path) -> Result<ManagedProcess> {
    cleanup_ports(&[WEB_PORT, HEALTH_PORT]);
    set_gateway_port(cwd)?;
    let gw = ManagedProcess::spawn("Gateway", nemesisbot_bin, &["gateway"], cwd)?;
    wait_for_http(
        &format!("http://127.0.0.1:{}/health", HEALTH_PORT),
        Duration::from_secs(30),
    )
    .await
    .context("Gateway health check failed")?;
    Ok(gw)
}

/// Spawn a background auto-approver for gateway approval cards
/// (BUG-20261203-023).
///
/// With `memory.enabled=true`, agent `memory_store`/`memory_forget` pass the
/// memory approval gate (GatewayMemoryGate, gateway bridges.rs) which blocks
/// up to 30s waiting for a human decision on the dashboard. ST tests have no
/// human — without an approver every memory_store burns the full 30s window,
/// and the `ws_send_and_recv` 30s reply budget times out before the bot's
/// final reply lands (observed: `Error: Timeout waiting for response (30s)`).
///
/// This task polls `approval.pending` over a second WS connection and
/// approves every card it finds — the real approval round-trip
/// (WSAPI `approval.respond`), not a bypass. It exits when the connection
/// drops (gateway killed) or after `budget_secs`, so tests can simply hold
/// the returned handle and let it die with them.
pub fn spawn_auto_approver(
    port: u16,
    token: &'static str,
    budget_secs: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use futures::{SinkExt, StreamExt};
        let mut stream = match test_harness::ws_connect(port, token).await {
            Ok(s) => s,
            Err(_) => return, // gateway not up yet / already torn down
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(budget_secs);
        let mut seq: u64 = 0;
        loop {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            seq += 1;
            let poll = serde_json::json!({
                "type": "request",
                "module": "approval",
                "cmd": "pending",
                "reqId": format!("mem-approver-poll-{}", seq),
                "data": {},
            });
            if stream
                .send(tokio_tungstenite::tungstenite::Message::Text(
                    poll.to_string().into(),
                ))
                .await
                .is_err()
            {
                break; // connection gone (gateway killed) — exit quietly
            }
            // Read until the response frame matching our reqId arrives.
            let mut pending_cards: Vec<serde_json::Value> = Vec::new();
            let expect = format!("mem-approver-poll-{}", seq);
            loop {
                let next = match tokio::time::timeout(Duration::from_secs(5), stream.next()).await {
                    Ok(n) => n,
                    Err(_) => break,
                };
                let msg = match next {
                    Some(Ok(m)) => m,
                    _ => break,
                };
                let tokio_tungstenite::tungstenite::Message::Text(text) = msg else {
                    continue;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if v.get("type").and_then(|t| t.as_str()) != Some("response")
                    || v.get("reqId").and_then(|r| r.as_str()) != Some(expect.as_str())
                {
                    continue;
                }
                // Handler result sits under data.pending (fallback: pending).
                let cards = v
                    .pointer("/data/pending")
                    .or_else(|| v.get("pending"))
                    .and_then(|p| p.as_array())
                    .cloned()
                    .unwrap_or_default();
                pending_cards = cards;
                break;
            }
            for card in &pending_cards {
                // Only approve the memory-facing cards (same allowlist as
                // agent-bench's spawn_memory_approver): the tool-internal
                // memory gate plus the ABAC file_delete backstop card that
                // memory_forget additionally triggers on the Windows
                // security template. Never blanket-approve unrelated cards.
                let op = card.get("operation").and_then(|o| o.as_str()).unwrap_or("");
                if op != "memory_store" && op != "memory_forget" && op != "file_delete" {
                    continue;
                }
                let Some(rid) = card.get("request_id").and_then(|r| r.as_str()) else {
                    continue;
                };
                seq += 1;
                let respond = serde_json::json!({
                    "type": "request",
                    "module": "approval",
                    "cmd": "respond",
                    "reqId": format!("mem-approver-resp-{}", seq),
                    "data": {
                        "request_id": rid,
                        "approved": true,
                    },
                });
                if stream
                    .send(tokio_tungstenite::tungstenite::Message::Text(
                        respond.to_string().into(),
                    ))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
}
