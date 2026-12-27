//! 配置备份导出导入（2026-12-02 off 档批）：白名单导出/导入往返（全保真
//! 搬家）+ redact 脱敏与 marker 还原语义 + traversal 拒绝 + 白名单跳过 +
//! 写前备份。夹具镜像 config/tests.rs。

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::config::ConfigHandler;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &Path) -> RequestContext {
    let ws = dir.to_string_lossy().to_string();
    RequestContext {
        session_id: "s-cfgio".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        state: Arc::new(AppState {
            cors_manager: None,
            events_snapshot: None,
            auth_token: String::new(),
            session_count: Arc::new(AtomicUsize::new(0)),
            workspace: Some(ws.clone()),
            home: Some(ws),
            version: "test".to_string(),
            start_time: Instant::now(),
            model_name: Arc::new(parking_lot::Mutex::new(String::new())),
            model_base: Arc::new(parking_lot::Mutex::new(String::new())),
            model_has_key: Arc::new(AtomicBool::new(false)),
            event_hub: Arc::new(EventHub::new()),
            running: Arc::new(AtomicBool::new(true)),
            session_manager: Arc::new(SessionManager::with_default_timeout()),
            inbound_tx: None,
            streaming_provider: None,
            ws_router: None,
            agent_service: None,
            data_store: None,
            memory_manager: None,
            forge: None,
            agent_loop: Arc::new(parking_lot::RwLock::new(None)),
            cluster: None,
            quic_relay: None,
            mail_plugin: None,
            cluster_service: None,
            cluster_log_dir: None,
            workflow_engine: None,
            #[cfg(feature = "workflow")]
            chat_secret_store: Arc::new(
                nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
            ),
            #[cfg(not(feature = "workflow"))]
            chat_secret_store: std::sync::Arc::new(()),
            #[cfg(feature = "workflow")]
            webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
            #[cfg(not(feature = "workflow"))]
            webhook_rate_limiter: Arc::new(()),
            internal_cmd_tx: None,
            estop: None,
            estop_audit: None,
            background_registry: None,
            signature_verify: None,
            skills_install_gate: None,
            session_stats: None,
            cron: None,
            board: None,
        }),
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 源目录布置（home == workspace 同根——与生产布局 home/config.json +
/// workspace/config/*.json 的相对形态一致）。
fn seed_source(dir: &Path) {
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::create_dir_all(dir.join("cluster")).unwrap();
    std::fs::write(
        dir.join("config.json"),
        serde_json::json!({
            "default_model": "test/testai-1.1",
            "security": { "level": "off" },
            "model_list": [
                { "model": "test/testai-1.1", "api_key": "REAL-KEY", "api_base": "http://127.0.0.1:9" }
            ],
            "agents": { "defaults": { "max_tokens": 65536 } },
            "channels": {
                "slack": { "bot_token": "xoxb-REAL", "app_token": "xapp-REAL" },
                "line": { "channel_secret": "CH-SECRET", "channel_access_token": "CH-ACCESS" },
                "wecom": { "encoding_aes_key": "AES-KEY" }
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("config/config.cluster.json"),
        serde_json::json!({ "enabled": true, "token": "CLUSTER-TOKEN", "port": 46187 }).to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("cluster/peers.toml"), "[node]\nid = \"node-a\"\n").unwrap();
    std::fs::write(dir.join("IDENTITY.md"), "# identity\n").unwrap();
}

async fn handle(
    handler: &ConfigHandler,
    cmd: &str,
    data: serde_json::Value,
    ctx: &RequestContext,
) -> serde_json::Value {
    handler
        .handle_cmd(cmd, Some(data), ctx)
        .await
        .unwrap()
        .unwrap()
}

fn zip_entry_names(zip_path: &Path) -> Vec<String> {
    let f = std::fs::File::open(zip_path).unwrap();
    let mut a = zip::ZipArchive::new(f).unwrap();
    (0..a.len())
        .map(|i| a.by_index(i).unwrap().name().unwrap().to_string())
        .collect()
}

fn read_zip_entry(zip_path: &Path, name: &str) -> Vec<u8> {
    let f = std::fs::File::open(zip_path).unwrap();
    let mut a = zip::ZipArchive::new(f).unwrap();
    let mut e = a.by_name(name).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut e, &mut buf).unwrap();
    buf
}

// ---- export ----

#[tokio::test]
async fn export_collects_whitelist_and_manifest() {
    let dir = tempfile::tempdir().unwrap();
    seed_source(dir.path());
    let ctx = make_ctx(dir.path());
    let out = handle(&ConfigHandler::new(), "export", serde_json::json!({}), &ctx).await;

    let zip_path = Path::new(out["saved"].as_str().unwrap());
    assert!(zip_path.is_file(), "zip 落在导出目录");
    let names = zip_entry_names(zip_path);
    for expect in [
        "manifest.json",
        "config.json",
        "workspace/config/config.cluster.json",
        "workspace/cluster/peers.toml",
        "workspace/IDENTITY.md",
    ] {
        assert!(
            names.iter().any(|n| n == expect),
            "包内缺 {expect}，实际 {names:?}"
        );
    }
    assert_eq!(names.len(), 5, "白名单恰好五个条目");
    assert_eq!(out["redacted"], false);
    assert_eq!(out["level"], "off", "manifest 记录导出期档位");

    // SOUL.md 缺席不进包也不报错（存在才进包）
    assert!(!names.iter().any(|n| n.contains("SOUL.md")));
}

#[tokio::test]
async fn export_redact_masks_sensitive_keys() {
    let dir = tempfile::tempdir().unwrap();
    seed_source(dir.path());
    let ctx = make_ctx(dir.path());
    let out = handle(
        &ConfigHandler::new(),
        "export",
        serde_json::json!({ "redact": true }),
        &ctx,
    )
    .await;
    assert_eq!(out["redacted"], true);
    assert!(
        out["redacted_count"].as_u64().unwrap() >= 6,
        "api_key + token + 4 复合形态凭据键: {}",
        out["redacted_count"]
    );

    let zip_path = Path::new(out["saved"].as_str().unwrap());
    let cfg: serde_json::Value =
        serde_json::from_slice(&read_zip_entry(zip_path, "config.json")).unwrap();
    assert_eq!(
        cfg["model_list"][0]["api_key"], "__REDACTED__",
        "redact 后包内不含真 key"
    );
    // BUG-20261203-011 回归锁：复合形态凭据键（出厂模板 10 个表外键代表）
    // 必须脱敏——精确匹配漏网形态
    assert_eq!(cfg["channels"]["slack"]["bot_token"], "__REDACTED__");
    assert_eq!(cfg["channels"]["slack"]["app_token"], "__REDACTED__");
    assert_eq!(cfg["channels"]["line"]["channel_secret"], "__REDACTED__");
    assert_eq!(
        cfg["channels"]["line"]["channel_access_token"],
        "__REDACTED__"
    );
    assert_eq!(cfg["channels"]["wecom"]["encoding_aes_key"], "__REDACTED__");
    // 数字值键不脱敏（词表只动非空字符串值——max_tokens 零误伤）
    assert_eq!(cfg["agents"]["defaults"]["max_tokens"], 65536);
    let cluster: serde_json::Value = serde_json::from_slice(&read_zip_entry(
        zip_path,
        "workspace/config/config.cluster.json",
    ))
    .unwrap();
    assert_eq!(cluster["token"], "__REDACTED__");
    // 非 JSON 面（peers.toml / 人格 md）不脱敏
    assert_eq!(
        read_zip_entry(zip_path, "workspace/IDENTITY.md"),
        b"# identity\n"
    );
}

// ---- import ----

#[tokio::test]
async fn import_roundtrip_full_fidelity_to_fresh_device() {
    let src = tempfile::tempdir().unwrap();
    seed_source(src.path());
    let src_ctx = make_ctx(src.path());
    let out = handle(
        &ConfigHandler::new(),
        "export",
        serde_json::json!({}),
        &src_ctx,
    )
    .await;
    let zip_path = out["saved"].as_str().unwrap().to_string();

    // 全新设备：空目录只有这份 zip
    let dst = tempfile::tempdir().unwrap();
    let dst_ctx = make_ctx(dst.path());
    let r = handle(
        &ConfigHandler::new(),
        "import",
        serde_json::json!({ "path": zip_path }),
        &dst_ctx,
    )
    .await;
    let imported = r["imported"].as_array().unwrap();
    assert_eq!(imported.len(), 4, "manifest 不落盘，四个白名单条目全导入");
    assert!(r["skipped"].as_array().unwrap().is_empty());
    assert_eq!(r["level"], "off", "manifest 元数据透出");

    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dst.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(
        cfg["model_list"][0]["api_key"], "REAL-KEY",
        "全保真导出回导密钥不丢"
    );
    assert_eq!(cfg["security"]["level"], "off");
    let cluster: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dst.path().join("config/config.cluster.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        cluster,
        serde_json::json!({ "enabled": true, "token": "CLUSTER-TOKEN", "port": 46187 }),
        "语义保真（JSON 家族按 pretty 落盘，字节形态不承诺）"
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("cluster/peers.toml")).unwrap(),
        "[node]\nid = \"node-a\"\n"
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("IDENTITY.md")).unwrap(),
        "# identity\n"
    );
    assert!(
        !dst.path().join("manifest.json").exists(),
        "manifest 是元数据不是落盘对象"
    );
    assert!(r["backup_dir"].as_str().is_some());
}

/// marker 还原两臂：有存量真值 → 还原；无存量 → 键摘除（绝不把占位串
/// 当真值落盘）。
#[tokio::test]
async fn import_redacted_marker_restores_or_drops() {
    let dst = tempfile::tempdir().unwrap();
    std::fs::write(
        dst.path().join("config.json"),
        serde_json::json!({
            "api_key": "EXISTING-KEY",
            "auth_token": "__REDACTED__",
            "keep": 1
        })
        .to_string(),
    )
    .unwrap();
    // 手造 redacted 形态 zip：api_key 有存量 → 还原；auth_token 存量同为
    // marker → 摘除；new_secret 无存量 → 摘除
    let zip_path = dst.path().join("redacted.zip");
    let f = std::fs::File::create(&zip_path).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("config.json", opts).unwrap();
    zw.write_all(
        serde_json::json!({
            "api_key": "__REDACTED__",
            "auth_token": "__REDACTED__",
            "new_secret": "__REDACTED__",
            "keep": 1
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    zw.finish().unwrap();

    let ctx = make_ctx(dst.path());
    let r = handle(
        &ConfigHandler::new(),
        "import",
        serde_json::json!({ "path": zip_path.to_string_lossy() }),
        &ctx,
    )
    .await;
    assert_eq!(r["redacted_markers_resolved"], 3);
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dst.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(cfg["api_key"], "EXISTING-KEY", "marker → 存量真值还原");
    assert!(cfg.get("auth_token").is_none(), "存量同为 marker → 摘除");
    assert!(cfg.get("new_secret").is_none(), "无存量 → 摘除");
    assert_eq!(cfg["keep"], 1);
}

// BUG-20261221-041：数组条目 marker 按身份指纹配对（非下标）——异序导入
// 跨条目凭据不错配。
#[tokio::test]
async fn import_redacted_array_reordered_matches_by_fingerprint() {
    let dst = tempfile::tempdir().unwrap();
    // 存量两条：alpha=KEY-A / beta=KEY-B。
    std::fs::write(
        dst.path().join("config.json"),
        serde_json::json!({
            "model_list": [
                { "model_name": "alpha", "model": "v/alpha", "api_key": "KEY-A" },
                { "model_name": "beta", "model": "v/beta", "api_key": "KEY-B" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    // 导入包同样两条但**顺序颠倒**、api_key 全 marker。
    let zip_path = dst.path().join("redacted-arr.zip");
    let f = std::fs::File::create(&zip_path).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("config.json", opts).unwrap();
    zw.write_all(
        serde_json::json!({
            "model_list": [
                { "model_name": "beta", "model": "v/beta", "api_key": "__REDACTED__" },
                { "model_name": "alpha", "model": "v/alpha", "api_key": "__REDACTED__" }
            ]
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    zw.finish().unwrap();

    let ctx = make_ctx(dst.path());
    let r = handle(
        &ConfigHandler::new(),
        "import",
        serde_json::json!({ "path": zip_path.to_string_lossy() }),
        &ctx,
    )
    .await;
    assert_eq!(r["redacted_markers_resolved"], 2);
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dst.path().join("config.json")).unwrap())
            .unwrap();
    // 指纹配对：beta 还原 KEY-B（下标 zip 会把 position 0 的 beta 配上
    // 存量 position 0 的 alpha=KEY-A——跨条目凭据错配）。
    assert_eq!(
        cfg["model_list"][0]["api_key"], "KEY-B",
        "beta 条目拿自己的 key: {cfg}"
    );
    assert_eq!(
        cfg["model_list"][1]["api_key"], "KEY-A",
        "alpha 条目拿自己的 key: {cfg}"
    );
}

// BUG-20261221-041 第二张脸：incoming 数组长于 existing 时 zip 短路，尾部
// 条目的 marker 不被遍历 → 占位串原样落盘。修复后越界条目按「无存量」摘除。
#[tokio::test]
async fn import_redacted_array_tail_marker_dropped_not_persisted() {
    let dst = tempfile::tempdir().unwrap();
    std::fs::write(
        dst.path().join("config.json"),
        serde_json::json!({
            "model_list": [
                { "model_name": "alpha", "model": "v/alpha", "api_key": "KEY-A" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    // 导入包两条（多出一条存量没有的 beta），api_key 全 marker。
    let zip_path = dst.path().join("redacted-tail.zip");
    let f = std::fs::File::create(&zip_path).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("config.json", opts).unwrap();
    zw.write_all(
        serde_json::json!({
            "model_list": [
                { "model_name": "alpha", "model": "v/alpha", "api_key": "__REDACTED__" },
                { "model_name": "beta", "model": "v/beta", "api_key": "__REDACTED__" }
            ]
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    zw.finish().unwrap();

    let ctx = make_ctx(dst.path());
    let r = handle(
        &ConfigHandler::new(),
        "import",
        serde_json::json!({ "path": zip_path.to_string_lossy() }),
        &ctx,
    )
    .await;
    // alpha 还原 + beta 摘除 = 2。
    assert_eq!(r["redacted_markers_resolved"], 2);
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dst.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(cfg["model_list"][0]["api_key"], "KEY-A");
    let tail_key = cfg["model_list"][1].get("api_key");
    assert!(
        tail_key != Some(&serde_json::Value::String("__REDACTED__".into())),
        "尾部条目占位串不得原样落盘: {cfg}"
    );
}

#[tokio::test]
async fn import_rejects_traversal_and_skips_non_whitelist() {
    let dst = tempfile::tempdir().unwrap();
    let zip_path = dst.path().join("evil.zip");
    let f = std::fs::File::create(&zip_path).unwrap();
    let mut zw = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default();
    zw.start_file("../evil.json", opts).unwrap();
    zw.write_all(br#"{"evil": true}"#).unwrap();
    zw.start_file("workspace/config/ok.json", opts).unwrap();
    zw.write_all(br#"{"ok": 1}"#).unwrap();
    // BUG-20261208-058：保留设备名主干条目（白名单内形态，靠名称闸拦截）。
    zw.start_file("workspace/config/CON.json", opts).unwrap();
    zw.write_all(br#"{"con": 1}"#).unwrap();
    // BUG-20261218-017：保留名主干带尾随空格（`NUL .json`，首 `.` 主干闸
    // 此前放行）与尾随点条目（`ok.json.` 别名形态）。
    zw.start_file("workspace/config/NUL .json", opts).unwrap();
    zw.write_all(br#"{"nul": 1}"#).unwrap();
    zw.start_file("workspace/config/ok.json.", opts).unwrap();
    zw.write_all(br#"{"alias": 1}"#).unwrap();
    zw.start_file("extra/file.txt", opts).unwrap();
    zw.write_all(b"noise").unwrap();
    zw.finish().unwrap();

    let ctx = make_ctx(dst.path());
    let r = handle(
        &ConfigHandler::new(),
        "import",
        serde_json::json!({ "path": zip_path.to_string_lossy() }),
        &ctx,
    )
    .await;
    let imported = r["imported"].as_array().unwrap();
    assert_eq!(imported, &["workspace/config/ok.json".to_string()]);
    let skipped = r["skipped"].as_array().unwrap();
    assert!(
        skipped.iter().any(|s| s["path"] == "../evil.json"
            && s["reason"].as_str().unwrap().contains("path traversal")),
        "traversal 条目拒绝: {skipped:?}"
    );
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "workspace/config/CON.json"
                && s["reason"]
                    .as_str()
                    .unwrap()
                    .contains("reserved device name")),
        "保留设备名条目拒绝: {skipped:?}"
    );
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "workspace/config/NUL .json"
                && s["reason"]
                    .as_str()
                    .unwrap()
                    .contains("reserved device name")),
        "保留名主干带尾随空格条目拒绝: {skipped:?}"
    );
    assert!(
        skipped
            .iter()
            .any(|s| s["path"] == "workspace/config/ok.json."
                && s["reason"]
                    .as_str()
                    .unwrap()
                    .contains("trailing dot or space")),
        "尾随点条目拒绝: {skipped:?}"
    );
    assert!(
        skipped.iter().any(|s| s["path"] == "extra/file.txt"
            && s["reason"].as_str().unwrap().contains("whitelist")),
        "白名单外条目跳过: {skipped:?}"
    );
    assert!(
        !dst.path().parent().unwrap().join("evil.json").exists(),
        "越界文件绝不落盘"
    );
    let ok: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dst.path().join("config/ok.json")).unwrap())
            .unwrap();
    assert_eq!(ok, serde_json::json!({ "ok": 1 }), "白名单条目照常导入");
}

#[tokio::test]
async fn import_backs_up_overwritten_files() {
    let src = tempfile::tempdir().unwrap();
    seed_source(src.path());
    let src_ctx = make_ctx(src.path());
    let out = handle(
        &ConfigHandler::new(),
        "export",
        serde_json::json!({}),
        &src_ctx,
    )
    .await;
    let zip_path = out["saved"].as_str().unwrap().to_string();

    // 目标已有旧 IDENTITY.md（内容不同）→ 导入覆盖前必须备份
    let dst = tempfile::tempdir().unwrap();
    std::fs::write(dst.path().join("IDENTITY.md"), "# old identity\n").unwrap();
    let dst_ctx = make_ctx(dst.path());
    let r = handle(
        &ConfigHandler::new(),
        "import",
        serde_json::json!({ "path": zip_path }),
        &dst_ctx,
    )
    .await;
    let backup_dir = r["backup_dir"].as_str().unwrap().to_string();
    assert_eq!(
        std::fs::read_to_string(Path::new(&backup_dir).join("workspace/IDENTITY.md")).unwrap(),
        "# old identity\n",
        "被覆盖文件按 zip 相对路径备份"
    );
    // 目标原本没有 config.json → 无备份条目
    assert!(!Path::new(&backup_dir).join("config.json").exists());
}

#[tokio::test]
async fn import_missing_zip_errors_loud() {
    let dst = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dst.path());
    let err = ConfigHandler::new()
        .handle_cmd(
            "import",
            Some(serde_json::json!({ "path": "no-such.zip" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("zip not found"), "loud 报错: {err}");
}

// ---------------------------------------------------------------------------
// BUG-20261227-076 回归锁：导出清单条目错误 loud（备份完备性合同——读不到
// ≠ 没有）。真 OS 条目中途 Err 无确定性注入手段（ReadDir 平台语义），锁走
// 条目流注入代表形态 + 真目录 happy path。
// ---------------------------------------------------------------------------

struct InjectedEntryErr;

impl Iterator for InjectedEntryErr {
    type Item = std::io::Result<std::fs::DirEntry>;
    fn next(&mut self) -> Option<Self::Item> {
        Some(Err(std::io::Error::other("注入条目失败")))
    }
}

#[test]
fn ws_config_names_entry_error_is_loud() {
    let dir = tempfile::tempdir().unwrap();
    let err = super::ws_config_names_in(InjectedEntryErr, dir.path()).unwrap_err();
    assert!(err.contains("导出清单不可信"), "err={err}");
    assert!(err.contains("注入条目失败"), "err={err}");
}

#[test]
fn ws_config_names_happy_filters_json_and_skips_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("a.json"), b"{}").unwrap();
    std::fs::write(cfg.join("b.txt"), b"x").unwrap();
    std::fs::write(cfg.join("c.json"), b"{}").unwrap();
    // 目录名带 .json 后缀 → is_file 过滤掉，不进清单。
    std::fs::create_dir_all(cfg.join("sub.json")).unwrap();
    let rd = std::fs::read_dir(&cfg).unwrap();
    let mut names = super::ws_config_names_in(rd, &cfg).unwrap();
    names.sort();
    assert_eq!(names, vec!["a.json".to_string(), "c.json".to_string()]);
}
