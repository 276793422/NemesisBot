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
    // 基准 = 启动挂载的同一份工具集（server 的工具条数是夹具实现细节，
    // 不硬编码：Go 夹具加内置工具后魔数断言即漂移红）。
    let initial = cov_snapshot_names(&al);
    assert!(
        !initial.is_empty() && initial.iter().all(|n| n.starts_with("mcp_swc_")),
        "启动挂载应在场: {initial:?}"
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
            assert!(
                names == initial,
                "第 {round} 轮翻开后应重挂回启动时同一份工具集: {names:?}（期望 {initial:?}）"
            );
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

// ---------------------------------------------------------------------------
// B70 同连接刷新（in-place refresh）loop 级对账。运行期目录信号（重连 /
// list_changed / unknown-tool）与 config 变更无关：配置未变的 server 在
// 在册连接上原地重拉目录，**目录确有变化才换装**；重拉失败保留在册工具
// 与 ack（旧处置先摘后重发现：失败 = 模型侧工具凭空消失；重启 server
// 进程 = 有状态 server 丢会话态）。
//
// 夹具：`test-tools/mcp/fake/inplace_server.py`（编译期 include_str!，与
// nemesis-mcp tests/b70_inplace_refresh.rs 同一份）。python 缺席诚实
// SKIP。旗标注入两形态：真实链路（unknown-tool 错误 / 自愈重握手置旗）
// 与测试 seam（manager note_runtime_stale_flag，模拟「信号已置位但目录
// 未变」）。
// ---------------------------------------------------------------------------

const B70_FAKE_SERVER: &str = include_str!("../../../../test-tools/mcp/fake/inplace_server.py");

type HookLog = Arc<parking_lot::Mutex<Vec<(Vec<String>, Vec<String>)>>>;

fn b70_python_command() -> Option<String> {
    for cand in ["python", "python3"] {
        let ok = std::process::Command::new(cand)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return Some(cand.to_string());
        }
    }
    None
}

/// B70 python 假 server 夹具（argv = `<catalog> <starts> <die>`；
/// `starts` 计每次进程启动，起不来那次也计）。
struct B70Fixture {
    py: String,
    catalog: std::path::PathBuf,
    starts: std::path::PathBuf,
    die: std::path::PathBuf,
}

impl B70Fixture {
    fn new(dir: &std::path::Path, catalog: &str) -> Option<Self> {
        let py = b70_python_command()?;
        let script = dir.join("b70_fake_server.py");
        std::fs::write(&script, B70_FAKE_SERVER).unwrap();
        let catalog_path = dir.join("b70_catalog.txt");
        let starts = dir.join("b70_starts.txt");
        let die = dir.join("b70_die.flag");
        std::fs::write(&catalog_path, catalog).unwrap();
        Some(Self {
            py,
            catalog: catalog_path,
            starts,
            die,
        })
    }

    fn set_catalog(&self, catalog: &str) {
        std::fs::write(&self.catalog, catalog).unwrap();
    }

    fn start_count(&self) -> usize {
        std::fs::read_to_string(&self.starts)
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0)
    }
}

/// 真 stdio server 配置条目（python 假 server）。
fn b70_server_entry(fx: &B70Fixture, dir: &std::path::Path, name: &str) -> serde_json::Value {
    let script = dir.join("b70_fake_server.py");
    serde_json::json!({
        "name": name,
        "command": fx.py,
        "args": [
            script.display().to_string(),
            fx.catalog.display().to_string(),
            fx.starts.display().to_string(),
            fx.die.display().to_string()
        ],
        "transport_type": "stdio",
        "env": [],
        "timeout": 15
    })
}

fn b70_hook(al: &AgentLoop) -> HookLog {
    let fired: HookLog = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink = Arc::clone(&fired);
    al.set_mcp_sync_hook(Arc::new(move |removed, added| {
        let mut removed = removed;
        removed.sort();
        let mut added_names: Vec<String> = added.into_iter().map(|(name, _)| name).collect();
        added_names.sort();
        sink.lock().push((removed, added_names));
    }));
    fired
}

async fn b70_call(al: &AgentLoop, name: &str) -> Result<String, String> {
    let tool = al
        .tools
        .read()
        .get(name)
        .cloned()
        .unwrap_or_else(|| panic!("工具 {name} 应在注册表: {:?}", cov_snapshot_names(al)));
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    tool.execute("{}", &ctx).await
}

fn b70_set_flag(al: &AgentLoop, server: &str, on: bool) {
    let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
    mgr.note_runtime_stale_flag(server, Arc::new(std::sync::atomic::AtomicBool::new(on)));
}

/// 某 server 名下在册工具（注册名 + 实例，按名排序）。
fn b70_registry_tools(al: &AgentLoop, server: &str) -> Vec<(String, Arc<dyn Tool>)> {
    let prefix = format!("mcp_{}_", nemesis_mcp::adapter::sanitize_name(server));
    let mut tools: Vec<(String, Arc<dyn Tool>)> = al
        .tools
        .read()
        .iter()
        .filter(|(name, _)| name.starts_with(&prefix))
        .map(|(name, tool)| (name.clone(), Arc::clone(tool)))
        .collect();
    tools.sort_by(|a, b| a.0.cmp(&b.0));
    tools
}

/// 「在册工具原样保留」三面：清单不变、工具实例同一（没被换装）、ack 在册
/// （对账干净，不落成下一轮 ghost/changed）。
fn b70_assert_kept(al: &AgentLoop, server: &str, before: &[(String, Arc<dyn Tool>)], phase: &str) {
    let after = b70_registry_tools(al, server);
    assert_eq!(after.len(), before.len(), "{phase}: 在册工具数不得改动");
    for ((name_before, tool_before), (name_after, tool_after)) in before.iter().zip(after.iter()) {
        assert_eq!(name_before, name_after, "{phase}: 在册工具清单不得改动");
        assert!(
            Arc::ptr_eq(tool_before, tool_after),
            "{phase}: 在册工具 {name_before} 的实例不得被替换"
        );
    }
    let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
    let (ghosts, changed) = mgr.stale_servers();
    assert!(
        ghosts.is_empty() && changed.is_empty(),
        "{phase}: ack 必须保留，对账应干净: ghosts={ghosts:?} changed={changed:?}"
    );
}

/// 刷新失败臂（回落全新发现也失败，无子进程）：在册工具、工具实例、ack
/// 全保留，钩子不触发；配置里已无此 server 的残留旗标置位 = 遗忘登记，
/// 不重挂、不惊动清单。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_runtime_refresh_failure_keeps_mounted_tools() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "rfa", "command": "definitely-not-a-real-cov-cmd", "args": [] }]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    mount_and_ack(&al, "rfa", &["mcp_rfa_echo", "mcp_rfa_add"]);
    let before = b70_registry_tools(&al, "rfa");
    assert_eq!(
        before.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        ["mcp_rfa_add", "mcp_rfa_echo"]
    );
    let fired = b70_hook(&al);

    // 运行期目录信号置位 → 对账 → 无在册连接回落全新发现 → 幽灵 command
    // 确定性失败 → 在册工具原样保留。
    b70_set_flag(&al, "rfa", true);
    al.check_mcp_reload();
    b70_assert_kept(&al, "rfa", &before, "刷新失败");
    assert!(fired.lock().is_empty(), "刷新失败不得触发同步钩子");
    {
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        assert!(
            mgr.take_runtime_stale_servers().is_empty(),
            "旗标一次性消费"
        );
    }

    // 无新信号：再对账清单不动。
    al.check_mcp_reload();
    b70_assert_kept(&al, "rfa", &before, "无新信号再对账");
    assert!(fired.lock().is_empty());

    // 配置里已无此 server 的残留置位：遗忘登记，不重挂、不惊动清单。
    let orphan = Arc::new(std::sync::atomic::AtomicBool::new(true));
    {
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        mgr.note_runtime_stale_flag("rfa-ghost", Arc::clone(&orphan));
    }
    al.check_mcp_reload();
    b70_assert_kept(&al, "rfa", &before, "配置外旗标");
    assert!(fired.lock().is_empty());
    // 登记已遗忘：同一 client 旗标之后再置位不进对账。
    orphan.store(true, std::sync::atomic::Ordering::Relaxed);
    let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
    assert!(
        mgr.take_runtime_stale_servers().is_empty(),
        "配置外名字的旗标登记应已遗忘"
    );
}

/// ghost 摘除（配置删除 server）连带遗忘旗标登记 + 释放在册连接句柄：
/// 旧 client 的残留置位不得落成下一轮「stale but no tools found」，
/// 无适配器持有的连接不滞留。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_ghost_purge_forgets_runtime_stale_flag() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([{ "name": "ga", "command": "definitely-not-a-real-cov-cmd", "args": [] }]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    mount_and_ack(&al, "ga", &["mcp_ga_echo"]);
    let fired = b70_hook(&al);
    // 在册连接句柄（mock transport；真 stdio 连接面的同连接刷新见下方
    // python 用例与 nemesis-mcp tests/b70_inplace_refresh.rs）。
    let client: Box<dyn nemesis_mcp::client::Client> =
        Box::new(nemesis_mcp::client::McpClient::new(Box::new(
            nemesis_mcp::transport::SharedMockTransport::new(),
        )));
    let shared: nemesis_mcp::adapter::SharedClient = Arc::new(tokio::sync::Mutex::new(client));
    let old_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
    {
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        mgr.note_mounted_client("ga", Some(Arc::clone(&shared)));
        // 拆除窗口内的在飞置位（unknown-tool / list_changed）。
        mgr.note_runtime_stale_flag("ga", Arc::clone(&old_flag));
    }

    // ghost 对账（配置删 server）：运行期 stale 与 ghost 同轮双命中走配置
    // 路径（摘除 + release）。
    tokio::time::sleep(Duration::from_millis(60)).await;
    write_mcp_cfg(&cfg, serde_json::json!([]));
    al.check_mcp_reload();
    assert!(cov_snapshot_names(&al).is_empty(), "ghost 应摘除全部工具");
    {
        let events = fired.lock();
        assert_eq!(events.len(), 1, "ghost 摘除触发一次钩子");
        assert_eq!(events[0].0, vec!["mcp_ga_echo".to_string()], "removed 投影");
        assert!(events[0].1.is_empty(), "ghost 摘除无 added");
    }
    {
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        assert!(mgr.mounted_client("ga").is_none(), "句柄登记应随摘除释放");
        let (ghosts, changed) = mgr.stale_servers();
        assert!(
            ghosts.is_empty() && changed.is_empty(),
            "摘除后对账应干净: ghosts={ghosts:?} changed={changed:?}"
        );
    }
    // 旧 client 的残留置位：登记已遗忘，不再进对账。
    old_flag.store(true, std::sync::atomic::Ordering::Relaxed);
    let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
    assert!(
        mgr.take_runtime_stale_servers().is_empty(),
        "ghost 摘除应遗忘旗标登记"
    );
}

/// 目录未变 = no-op：信号置位但重拉目录与在册一致 → 不摘不挂、不惊动
/// 同步钩子、工具实例同一、server 进程零重启。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_runtime_refresh_unchanged_catalog_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let Some(fx) = B70Fixture::new(dir.path(), "echo\nadd\n") else {
        eprintln!("SKIP: python/python3 不在 PATH —— B70 同连接刷新回归需要假 MCP server 进程");
        return;
    };
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([b70_server_entry(&fx, dir.path(), "nc")]),
    );

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    let before = b70_registry_tools(&al, "nc");
    assert_eq!(
        before.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        ["mcp_nc_add", "mcp_nc_echo"]
    );
    assert_eq!(fx.start_count(), 1);
    let fired = b70_hook(&al);

    // 信号已置位、目录未改（重连 / 握手类信号后的常态）。
    b70_set_flag(&al, "nc", true);
    al.check_mcp_reload();

    b70_assert_kept(&al, "nc", &before, "目录未变");
    assert!(fired.lock().is_empty(), "目录未变不得触发同步钩子");
    assert_eq!(fx.start_count(), 1, "目录未变不得重启 server 进程");
    {
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        assert!(mgr.take_runtime_stale_servers().is_empty());
    }
    // 在册工具照常可调（同一连接未被动过）。
    let out = b70_call(&al, "mcp_nc_echo").await;
    assert!(
        out.as_deref().unwrap_or("").contains("pong:echo"),
        "目录未变后在册工具应照常可调: {out:?}"
    );
    assert_eq!(fx.start_count(), 1, "调用不得重启 server 进程");
}

/// 失败 → 恢复换装全链（真 stdio 连接）：unknown-tool 置旗 → 刷新时
/// server 退出且起不来 → 刷新失败、在册工具全保留、不自行重试 → server
/// 恢复后下一次调用经自愈重握手置旗 → 再对账同连接换装（摘旧挂新，钩子
/// 携带两侧名单，换装不再重启进程）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_reload_runtime_refresh_failure_then_recovery_swaps_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let Some(fx) = B70Fixture::new(dir.path(), "echo\ngone\n") else {
        eprintln!("SKIP: python/python3 不在 PATH —— B70 同连接刷新回归需要假 MCP server 进程");
        return;
    };
    let cfg = dir.path().join("config.mcp.json");
    write_mcp_cfg(
        &cfg,
        serde_json::json!([b70_server_entry(&fx, dir.path(), "fr")]),
    );
    let mounted = vec!["mcp_fr_echo".to_string(), "mcp_fr_gone".to_string()];
    let swapped = vec!["mcp_fr_echo".to_string(), "mcp_fr_ping".to_string()];

    let mut al = AgentLoop::new(Box::new(CovMcpProvider), cov_config());
    al.enable_mcp_reload(cfg.clone());
    let before = b70_registry_tools(&al, "fr");
    assert_eq!(
        before.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        mounted
    );
    assert_eq!(fx.start_count(), 1);
    let fired = b70_hook(&al);

    // 目录换版后调已下线工具：unknown-tool 错误置旗（触发③）。
    fx.set_catalog("# v2\necho\nping\n");
    let out = b70_call(&al, "mcp_fr_gone").await;
    assert!(out.is_err(), "已下线工具调用应失败: {out:?}");
    assert_eq!(fx.start_count(), 1, "unknown-tool 自愈重拉不重启进程");

    // 对账时 server 退出且起不来 → 刷新失败（传输死亡恢复臂 respawn 一次
    // 即败）：在册工具、实例、ack 全保留，钩子不触发。
    std::fs::write(&fx.die, "on").unwrap();
    al.check_mcp_reload();
    b70_assert_kept(&al, "fr", &before, "刷新失败");
    assert!(fired.lock().is_empty(), "刷新失败不得触发同步钩子");
    let failed_at = fx.start_count();
    assert!(
        failed_at > 1,
        "刷新失败 = 恢复臂 respawn 尝试应被启动计数记到，实际 {failed_at}"
    );

    // 不自动重试：无新信号的再对账不再碰 server（起不来的重试也会计
    // 一次启动，计数不变 = 没重试）。
    al.check_mcp_reload();
    b70_assert_kept(&al, "fr", &before, "无新信号再对账");
    assert!(fired.lock().is_empty());
    assert_eq!(fx.start_count(), failed_at, "刷新失败后不得自行重试");

    // server 恢复：在册工具照常可调——自愈闸重握手（恰好一次 respawn）并
    // 置旗；重握手本身不换装（换装归对账）。
    std::fs::remove_file(&fx.die).unwrap();
    let out = b70_call(&al, "mcp_fr_echo").await;
    assert!(
        out.as_deref().unwrap_or("").contains("pong:echo"),
        "恢复后保留的在册工具应照常可调: {out:?}"
    );
    assert_eq!(
        fx.start_count(),
        failed_at + 1,
        "自愈重握手恰好 respawn 一次"
    );
    assert_eq!(
        cov_snapshot_names(&al),
        mounted,
        "重握手本身不换装（换装归对账）"
    );

    // 自愈重握手置旗 → 再对账同连接换装：摘旧挂新，换装不再重启进程。
    al.check_mcp_reload();
    assert_eq!(cov_snapshot_names(&al), swapped, "恢复后应换上新目录");
    assert_eq!(
        fx.start_count(),
        failed_at + 1,
        "同连接换装不得重启 server 进程"
    );
    {
        let events = fired.lock();
        assert_eq!(events.len(), 1, "目录确有变化的换装触发一次钩子");
        assert_eq!(events[0].0, mounted, "removed = 旧目录全量");
        assert_eq!(events[0].1, swapped, "added = 新目录全量");
    }
    {
        let mgr = al.mcp_manager.as_ref().unwrap().lock().unwrap();
        let (ghosts, changed) = mgr.stale_servers();
        assert!(
            ghosts.is_empty() && changed.is_empty(),
            "换装后对账干净: ghosts={ghosts:?} changed={changed:?}"
        );
        assert!(mgr.take_runtime_stale_servers().is_empty());
    }
    let out = b70_call(&al, "mcp_fr_ping").await;
    assert!(
        out.as_deref().unwrap_or("").contains("pong:ping"),
        "新目录工具应可调: {out:?}"
    );
    assert_eq!(fx.start_count(), failed_at + 1, "调用新工具不得重启进程");
}
