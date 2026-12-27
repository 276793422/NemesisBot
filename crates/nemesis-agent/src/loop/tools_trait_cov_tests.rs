// loop/tools_trait.rs 覆盖率补充测试（enable_mcp_reload 启用/停用两臂 +
// 幽灵 server 发现失败诚实面 / check_mcp_reload 热重载新 server 发现 /
// record_tool_validation_stats 落账）。
//
// 幽灵 server（command 指向不存在的可执行文件）让 discover_tools 在
// spawn 阶段确定性失败——不依赖真实 MCP server。block_in_place 需要
// multi_thread runtime（current_thread 下 panic）。

use super::*;
use std::sync::Arc;
use std::time::Duration;

struct CovMcpProvider;

#[async_trait]
impl crate::r#loop::LlmProvider for CovMcpProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<crate::r#loop::LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<crate::r#loop::LlmResponse, String> {
        Ok(crate::r#loop::LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "ok".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn cov_config() -> crate::types::AgentConfig {
    crate::types::AgentConfig {
        model: "test-model".to_string(),
        system_prompt: None,
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn mcp_config(path: &std::path::Path, server_name: &str) {
    std::fs::write(
        path,
        serde_json::json!({
            "enabled": true,
            "servers": [{
                "name": server_name,
                "command": "definitely-not-a-real-cov-cmd",
                "args": []
            }]
        })
        .to_string(),
    )
    .unwrap();
}

/// 停用形态：manager 照存（未来启用探测），快照刷新为空。
#[tokio::test]
async fn enable_mcp_reload_disabled_config_keeps_manager() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    std::fs::write(&cfg, r#"{"enabled": false, "servers": []}"#).unwrap();

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg);

    // 无 mcp_ 前缀工具 → 快照空。
    assert!(al.mcp_tool_snapshot().read().is_empty());
    // check_mcp_reload 无变化 → no-op 不 panic。
    al.check_mcp_reload();
}

/// 启用 + 幽灵 server：发现确定性失败 → warn，不影响 loop 状态。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enable_mcp_reload_ghost_server_reports_discovery_failure() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    mcp_config(&cfg, "ghost");

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg);
    al.check_mcp_reload();

    // 发现失败 → 无工具注册，快照空。
    assert!(al.mcp_tool_snapshot().read().is_empty());
}

/// 热重载：配置变更（换 ghost server 名）→ check_config_changed 命中 →
/// find_new_servers 判新（旧注册前缀为空）→ 再发现、再失败、诚实 warn。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_mcp_reload_rediscovers_after_config_change() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    mcp_config(&cfg, "ghost_a");

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());

    // NTFS mtime 粒度防抖。
    tokio::time::sleep(Duration::from_millis(60)).await;
    mcp_config(&cfg, "ghost_b");

    al.check_mcp_reload();
    assert!(al.mcp_tool_snapshot().read().is_empty());
}

/// record_tool_validation_stats：DataStore 在位 → 天×模型 upsert 落账。
#[test]
fn record_tool_validation_stats_persists_rows() {
    let dir = tempfile::tempdir().unwrap();
    let ds = Arc::new(nemesis_data::DataStore::open(&dir.path().join("data.db")).unwrap());

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.data_store = Some(ds.clone());
    al.record_tool_validation_stats("test-model", true);
    al.record_tool_validation_stats("test-model", false);
    al.record_tool_validation_stats("test-model", false);

    let health = ds.query_model_tool_health(1).unwrap();
    assert_eq!(health.len(), 1, "one model row: {health:?}");
    assert_eq!(health[0].model, "test-model");
    assert_eq!(health[0].tool_calls, 3);
    assert_eq!(health[0].validation_failures, 1);
}

/// 无 DataStore → 静默跳过（不 panic）。
#[test]
fn record_tool_validation_stats_without_store_is_noop() {
    let al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.record_tool_validation_stats("test-model", true);
}

// ---------------------------------------------------------------------------
// Phase 5 F1：mcp_image_sink_for_root 槽闭包矩阵
// ---------------------------------------------------------------------------

const SINK_PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// root 在场 + PNG magic → 落盘成功，路径在 `{root}/temp/mcp/` 下、
/// 内容寻址命名 mcp_{sha8}_{millis}.png、字节原样。
#[test]
fn sink_root_saves_png_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let sink = mcp_image_sink_for_root(Some(dir.path().to_path_buf())).unwrap();
    let path = sink("image/png", &SINK_PNG_MAGIC).expect("sink should save");
    let p = std::path::PathBuf::from(&path);
    assert!(p.starts_with(dir.path().join("temp").join("mcp")));
    assert_eq!(p.extension().and_then(|e| e.to_str()), Some("png"));
    assert_eq!(std::fs::read(&p).unwrap(), SINK_PNG_MAGIC);
}

/// magic 失手（假 PNG 头 + mime=image/png）→ mime 映射回落仍落 jpg/png。
#[test]
fn sink_mime_fallback_when_magic_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let sink = mcp_image_sink_for_root(Some(dir.path().to_path_buf())).unwrap();
    // BMP magic 实际可嗅探——用完全未知字节 + jpeg mime 验证 mime 回落。
    let path = sink("image/jpeg", b"unknown-bytes").expect("mime fallback saves");
    assert!(
        std::path::PathBuf::from(&path)
            .extension()
            .and_then(|e| e.to_str())
            == Some("jpg")
    );
}

/// 非 image/* mime + 非图片字节 → 拒收 None（adapter 回落旧占位）。
#[test]
fn sink_rejects_unknown_bytes_and_mime() {
    let dir = tempfile::tempdir().unwrap();
    let sink = mcp_image_sink_for_root(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(sink("application/octet-stream", b"junk-data"), None);
}

/// root 缺席 → 槽本身 None（旧占位行为，零回归臂）。
#[test]
fn sink_none_without_root() {
    assert!(mcp_image_sink_for_root(None).is_none());
}

/// ext_from_mime 映射表 + 参数段剥离。
#[test]
fn ext_from_mime_table() {
    assert_eq!(ext_from_mime("image/png"), Some("png"));
    assert_eq!(ext_from_mime("image/jpeg; charset=binary"), Some("jpg"));
    assert_eq!(ext_from_mime("IMAGE/WEBP"), Some("webp"));
    assert_eq!(ext_from_mime("image/x-unknown"), None);
    assert_eq!(ext_from_mime(""), None);
    // BUG-20261209-019：mime 回落只允许水合链可消费的四格式——bmp 不在
    // magic 签名表 / media_type_for_path，产出假 saved 真永废，一律拒收。
    assert_eq!(ext_from_mime("image/bmp"), None);
    assert_eq!(ext_from_mime("image/bmp; charset=binary"), None);
}

/// BUG-20261209-019：真实 BMP 字节（magic `BM` 不在签名表）+ image/bmp
/// mime → 拒收 None（adapter 回落诚实元信息注记），不得落盘假 saved——
/// 修复前此臂产出 `.bmp` 落盘 + `[Image saved]` 注记，随后每轮水合
/// NotImage → `[图片已失效]` 占位死循环。
#[test]
fn sink_rejects_bmp_mime_and_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let sink = mcp_image_sink_for_root(Some(dir.path().to_path_buf())).unwrap();
    // 真 BMP 头（"BM" + 任意文件长度字段）。
    let bmp_bytes = [b'B', b'M', 0x36, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert_eq!(sink("image/bmp", &bmp_bytes), None);
    // 大小写/参数形态 mime 同拒。
    assert_eq!(sink("IMAGE/BMP; charset=binary", &bmp_bytes), None);
}

// ---------------------------------------------------------------------------
// BUG-20261217-019：热重载对账移除臂（ghost 摘除 / changed 摘除+重挂载 /
// 幸存 server 不波及）。发现阶段用幽灵 command 确定性失败（同上不依赖真实
// MCP server），挂载与 ack 由测试手工驱动（与生产成功臂同代码路径：
// register_mcp_tool + mgr.ack_server）。
// ---------------------------------------------------------------------------

struct CovFakeMcpTool {
    def: nemesis_mcp::adapter::ToolDefinition,
}

impl CovFakeMcpTool {
    fn new(name: &str) -> Self {
        Self {
            def: nemesis_mcp::adapter::ToolDefinition {
                name: name.to_string(),
                description: "cov fake mcp tool".to_string(),
                parameters: serde_json::json!({"type": "object"}),
                annotations: None,
            },
        }
    }
}

#[async_trait]
impl nemesis_mcp::adapter::Tool for CovFakeMcpTool {
    fn definition(&self) -> &nemesis_mcp::adapter::ToolDefinition {
        &self.def
    }

    async fn execute(&self, _args: serde_json::Value) -> nemesis_mcp::adapter::ToolResult {
        nemesis_mcp::adapter::ToolResult::ok("cov-fake-ok")
    }
}

fn mount_and_ack(al: &AgentLoop, server: &str, tools: &[&str]) {
    {
        let mut mgr = al
            .mcp_manager
            .as_ref()
            .expect("mcp_manager stored")
            .lock()
            .unwrap();
        mgr.ack_server(server);
    }
    for t in tools {
        al.register_mcp_tool(Box::new(CovFakeMcpTool::new(t)), server);
    }
    // 快照是手动刷新投影（生产由 check_mcp_reload 末尾刷新）——挂载后补刷。
    al.refresh_mcp_snapshot();
}

fn write_mcp_cfg(path: &std::path::Path, servers: serde_json::Value) {
    std::fs::write(
        path,
        serde_json::json!({ "enabled": true, "servers": servers }).to_string(),
    )
    .unwrap();
}

/// ghost：配置删除 server → 工具摘除 + ack 清 + 快照同步。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_purges_removed_server_tools() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "testa", "command": "definitely-not-a-real-cov-cmd", "args": [] }]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    mount_and_ack(&al, "testa", &["mcp_testa_echo", "mcp_testa_add"]);
    assert_eq!(al.mcp_tool_snapshot().read().len(), 2);

    tokio::time::sleep(Duration::from_millis(60)).await;
    write_mcp_cfg(&cfg, serde_json::json!([]));

    al.check_mcp_reload();
    assert!(
        al.mcp_tool_snapshot().read().is_empty(),
        "被删 server 工具应全部摘除"
    );
    let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty() && changed.is_empty(), "ack 应已清干净");
}

/// changed：同名 server 换定义（指纹漂移）→ 摘除后判新重挂载；重发现
/// 失败（幽灵 command）诚实 warn，但旧定义必须已不再供给。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_purges_and_rediscovers_changed_server() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "testb", "command": "definitely-not-a-real-cov-cmd", "args": ["v1"] }]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    mount_and_ack(&al, "testb", &["mcp_testb_echo"]);
    assert_eq!(al.mcp_tool_snapshot().read().len(), 1);

    tokio::time::sleep(Duration::from_millis(60)).await;
    // 同名换 args（指纹漂移）；command 保持幽灵 → 重发现诚实失败。
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "testb", "command": "definitely-not-a-real-cov-cmd", "args": ["v2"] }]),
    );

    al.check_mcp_reload();
    assert!(
        al.mcp_tool_snapshot().read().is_empty(),
        "旧定义工具应摘除（新发现失败后不得残留旧供给）"
    );
    let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty() && changed.is_empty());
}

/// 幸存者：两 server 只删其一 → 被删侧摘除、幸存侧工具与 ack 完好。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_removal_spares_surviving_server() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([
            { "name": "keepa", "command": "definitely-not-a-real-cov-cmd", "args": [] },
            { "name": "killb", "command": "definitely-not-a-real-cov-cmd", "args": [] }
        ]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    mount_and_ack(&al, "keepa", &["mcp_keepa_echo"]);
    mount_and_ack(&al, "killb", &["mcp_killb_echo"]);
    assert_eq!(al.mcp_tool_snapshot().read().len(), 2);

    tokio::time::sleep(Duration::from_millis(60)).await;
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "keepa", "command": "definitely-not-a-real-cov-cmd", "args": [] }]),
    );

    al.check_mcp_reload();
    let snap = al.mcp_tool_snapshot();
    let names: Vec<String> = snap.read().iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, vec!["mcp_keepa_echo".to_string()], "幸存侧不得波及");
    let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty() && changed.is_empty());
}

/// BUG-20261217-019 第二腿：移除臂钩子投影——ghost purge 触发钩子，
/// removed 携带被摘注册名；added 空（发现失败）不触发。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_sync_hook_removed_arm() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "hooka", "command": "definitely-not-a-real-cov-cmd", "args": [] }]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    mount_and_ack(&al, "hooka", &["mcp_hooka_echo"]);

    let fired: std::sync::Arc<parking_lot::Mutex<Vec<(Vec<String>, Vec<String>)>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let fired2 = std::sync::Arc::clone(&fired);
    al.set_mcp_sync_hook(std::sync::Arc::new(move |removed, added| {
        fired2
            .lock()
            .push((removed, added.into_iter().map(|(n, _)| n).collect()));
    }));

    tokio::time::sleep(Duration::from_millis(60)).await;
    write_mcp_cfg(&cfg, serde_json::json!([]));
    al.check_mcp_reload();

    {
        let events = fired.lock();
        assert_eq!(events.len(), 1, "ghost purge 应触发一次钩子");
        assert_eq!(
            events[0].0,
            vec!["mcp_hooka_echo".to_string()],
            "removed 应含被摘注册名"
        );
        assert!(events[0].1.is_empty(), "发现失败臂无 added");
    }

    // added 全空（配置加新名但发现失败）→ 不触发第二次。
    tokio::time::sleep(Duration::from_millis(60)).await;
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "hookb", "command": "definitely-not-a-real-cov-cmd", "args": [] }]),
    );
    al.check_mcp_reload();
    assert_eq!(
        fired.lock().len(),
        1,
        "removed/added 均空的重载不得触发钩子"
    );
}

/// BUG-20261217-019 第二腿：added 臂钩子投影（真 stdio server；产物缺席
/// 诚实 SKIP，同 test_server_e2e 机器依赖惯例）——热加 server 重挂后
/// 钩子携带新注册名，注册表同步可见。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_sync_hook_added_arm() {
    let exe = [
        std::path::PathBuf::from("../../test-tools/mcp/server/mcp-test-server.exe"),
        std::path::PathBuf::from("../../test-tools/mcp/server/mcp-test-server"),
    ]
    .into_iter()
    .find(|p| p.exists());
    let Some(server_exe) = exe else {
        eprintln!(
            "SKIP: mcp-test-server not built — run: cd test-tools/mcp/server && go build -o mcp-test-server.exe ."
        );
        return;
    };
    let exe_abs = std::fs::canonicalize(server_exe).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "hookra", "command": exe_abs.to_string_lossy(), "args": [],
                             "transport_type": "stdio", "env": {}, "timeout": 15 }]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    // 启动挂载真实成功（ra 已在注册表）——钩子尚未注册（gateway 时序同款）。
    assert!(
        al.mcp_tool_snapshot()
            .read()
            .iter()
            .any(|e| e.name.starts_with("mcp_hookra_")),
        "启动挂载应在场"
    );

    let fired: std::sync::Arc<parking_lot::Mutex<Vec<(Vec<String>, Vec<String>)>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let fired2 = std::sync::Arc::clone(&fired);
    al.set_mcp_sync_hook(std::sync::Arc::new(move |removed, added| {
        fired2
            .lock()
            .push((removed, added.into_iter().map(|(n, _)| n).collect()));
    }));

    // 热加第二个 server（真 exe）→ 重挂 → 钩子 added 携带 rb 注册名。
    tokio::time::sleep(Duration::from_millis(60)).await;
    write_mcp_cfg(
        &cfg,
        serde_json::json!([
            { "name": "hookra", "command": exe_abs.to_string_lossy(), "args": [],
              "transport_type": "stdio", "env": {}, "timeout": 15 },
            { "name": "hookrb", "command": exe_abs.to_string_lossy(), "args": [],
              "transport_type": "stdio", "env": {}, "timeout": 15 }
        ]),
    );
    al.check_mcp_reload();

    {
        let events = fired.lock();
        assert_eq!(events.len(), 1, "热加重挂应触发一次钩子");
        assert!(events[0].0.is_empty(), "无移除");
        assert!(
            events[0].1.iter().all(|n| n.starts_with("mcp_hookrb_")) && !events[0].1.is_empty(),
            "added 应为 hookrb 注册名，实际 {:?}",
            events[0].1
        );
    }
    assert!(
        al.mcp_tool_snapshot()
            .read()
            .iter()
            .any(|e| e.name.starts_with("mcp_hookrb_")),
        "hookrb 工具应在注册表可见"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261228-083：总开关并入热重载对账。此前开关只住启动臂
// （`is_enabled` 门）——重载臂对账内核（stale_servers / find_new_servers）
// 不读开关：关闭态下任意配置变更照挂 server；true→false 翻转对运行期零
// 作用（工具滞留注册表、stdio 子进程照常存活）。
// ---------------------------------------------------------------------------

/// 真 stdio 测试服务器产物（缺席诚实 SKIP，同 test_server_e2e 惯例）。
fn cov_real_server_exe() -> Option<std::path::PathBuf> {
    [
        std::path::PathBuf::from("../../test-tools/mcp/server/mcp-test-server.exe"),
        std::path::PathBuf::from("../../test-tools/mcp/server/mcp-test-server"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

fn cov_real_server_entry(name: &str, exe_abs: &std::path::Path) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "command": exe_abs.to_string_lossy(),
        "args": [],
        "transport_type": "stdio",
        "env": [],
        "timeout": 15
    })
}

fn cov_snapshot_names(al: &AgentLoop) -> Vec<String> {
    let mut names: Vec<String> = al
        .mcp_tool_snapshot()
        .read()
        .iter()
        .map(|e| e.name.clone())
        .collect();
    names.sort();
    names
}

/// true→false 翻转（条目逐字节不变，指纹不漂移）：已挂载工具全部摘除 +
/// ack 清 + 钩子 removed 投影——与 ghost 摘除同臂。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_disable_switch_unmounts_tools_and_fires_hook() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    let entry = serde_json::json!({
        "name": "swa",
        "command": "definitely-not-a-real-cov-cmd",
        "args": []
    });
    write_mcp_cfg(&cfg, serde_json::json!([entry.clone()]));

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    mount_and_ack(&al, "swa", &["mcp_swa_echo", "mcp_swa_add"]);
    assert_eq!(al.mcp_tool_snapshot().read().len(), 2);

    let fired: std::sync::Arc<parking_lot::Mutex<Vec<(Vec<String>, Vec<String>)>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let fired2 = std::sync::Arc::clone(&fired);
    al.set_mcp_sync_hook(std::sync::Arc::new(move |removed, added| {
        fired2
            .lock()
            .push((removed, added.into_iter().map(|(n, _)| n).collect()));
    }));

    tokio::time::sleep(Duration::from_millis(60)).await;
    // 只翻开关：server 条目原样在册。
    std::fs::write(
        &cfg,
        serde_json::json!({ "enabled": false, "servers": [entry] }).to_string(),
    )
    .unwrap();

    al.check_mcp_reload();
    assert!(
        al.mcp_tool_snapshot().read().is_empty(),
        "开关关闭后已挂载工具必须全部摘除，实际 {:?}",
        cov_snapshot_names(&al)
    );
    {
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        let (ghosts, changed) = mgr.stale_servers();
        assert!(ghosts.is_empty() && changed.is_empty(), "ack 应已清干净");
    }
    let events = fired.lock();
    assert_eq!(events.len(), 1, "开关摘除应触发一次钩子");
    let mut removed = events[0].0.clone();
    removed.sort();
    assert_eq!(
        removed,
        vec!["mcp_swa_add".to_string(), "mcp_swa_echo".to_string()],
        "removed 应含被摘注册名"
    );
    assert!(events[0].1.is_empty(), "关闭态无 added");
}

/// 关闭态下配置变更（真 stdio server 热加）：不得收编——不 spawn、不供给。
/// 旧实现：启动臂按开关不挂载，重载臂却照挂（同一份配置「重启前能用、
/// 重启后消失」）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_disabled_config_change_mounts_nothing() {
    let Some(server_exe) = cov_real_server_exe() else {
        eprintln!(
            "SKIP: mcp-test-server not built — run: cd test-tools/mcp/server && go build -o mcp-test-server.exe ."
        );
        return;
    };
    let exe_abs = std::fs::canonicalize(server_exe).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    std::fs::write(
        &cfg,
        serde_json::json!({
            "enabled": false,
            "servers": [cov_real_server_entry("swa", &exe_abs)]
        })
        .to_string(),
    )
    .unwrap();

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    assert!(
        al.mcp_tool_snapshot().read().is_empty(),
        "启动臂按开关不挂载（既有语义）"
    );

    // 关闭态热加第二个 server → 重载臂不得收编任何一个。
    tokio::time::sleep(Duration::from_millis(60)).await;
    std::fs::write(
        &cfg,
        serde_json::json!({
            "enabled": false,
            "servers": [
                cov_real_server_entry("swa", &exe_abs),
                cov_real_server_entry("swb", &exe_abs)
            ]
        })
        .to_string(),
    )
    .unwrap();
    al.check_mcp_reload();
    let names = cov_snapshot_names(&al);
    assert!(names.is_empty(), "关闭态重载不得挂载，实际 {names:?}");

    // 对照组（证明 server 本身可挂、并非发现失败凑巧为空）：翻开后同一
    // 份配置两个 server 全部收编。
    tokio::time::sleep(Duration::from_millis(60)).await;
    let mut enabled_cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    enabled_cfg["enabled"] = serde_json::Value::Bool(true);
    std::fs::write(&cfg, enabled_cfg.to_string()).unwrap();
    al.check_mcp_reload();
    let names = cov_snapshot_names(&al);
    assert!(
        names.iter().any(|n| n.starts_with("mcp_swa_"))
            && names.iter().any(|n| n.starts_with("mcp_swb_")),
        "翻开后两 server 应全部挂载，实际 {names:?}"
    );
}

/// 开→关→开（真 stdio server）：关 = 工具全摘；开 = 判新重挂（ack 随
/// 摘除清除后重新登记），循环可重复。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_switch_off_then_on_unmounts_and_remounts() {
    let Some(server_exe) = cov_real_server_exe() else {
        eprintln!(
            "SKIP: mcp-test-server not built — run: cd test-tools/mcp/server && go build -o mcp-test-server.exe ."
        );
        return;
    };
    let exe_abs = std::fs::canonicalize(server_exe).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    let servers = serde_json::json!([cov_real_server_entry("swc", &exe_abs)]);
    write_mcp_cfg(&cfg, servers.clone());

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    let mounted =
        |names: &[String]| names.len() == 4 && names.iter().all(|n| n.starts_with("mcp_swc_"));
    assert!(
        mounted(&cov_snapshot_names(&al)),
        "启动挂载应在场: {:?}",
        cov_snapshot_names(&al)
    );

    for (round, enabled) in [(1, false), (2, true), (3, false)] {
        tokio::time::sleep(Duration::from_millis(60)).await;
        std::fs::write(
            &cfg,
            serde_json::json!({ "enabled": enabled, "servers": servers.clone() }).to_string(),
        )
        .unwrap();
        al.check_mcp_reload();
        let names = cov_snapshot_names(&al);
        if enabled {
            assert!(mounted(&names), "第 {round} 轮翻开后应重挂: {names:?}");
        } else {
            assert!(names.is_empty(), "第 {round} 轮关闭后应全摘: {names:?}");
        }
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        let (ghosts, changed) = mgr.stale_servers();
        drop(mgr);
        assert!(
            ghosts.is_empty() && changed.is_empty(),
            "第 {round} 轮对账后应干净: ghosts={ghosts:?} changed={changed:?}"
        );
    }
}
