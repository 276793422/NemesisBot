//! skills.rs 私有面覆盖（quality-hardening goal 冲刺，web，
//! 2026-08-26）。
//!
//! `skills_more_tests.rs` / `skills_extra_tests.rs`（handlers 级公共 API）
//! 已覆盖 installed/detail/open_dir/uninstall/config.*/source.*/dispatch
//! 校验臂、install already+unknown-registry、shop_detail/shop_code 的
//! unknown-registry 臂、browse 的 sort/limit 参数臂。本模块补它们够不到的：
//!
//! - `learn` 三态（bridge 缺失 / 队列 send 失败 / 成功投递 prompt）
//! - `parse_github_url` 全解析臂（https/http/.git 剥离/git@/shorthand/错误）
//! - `load_registry_config` 三臂（文件缺失/损坏/合法）
//! - `source_add` 重名拒绝臂（在 spawn_blocking 探测**之前**，无网络）
//! - ClawHub 网络臂（wiremock 假 ClawHub）：search 成功+installed 标记 /
//!   search 失败映射 / browse 成功+next_cursor / shop_detail 成功+convex
//!   error / shop_code file API / install ZIP 成功 + convex error
//!
//! 结构性豁免候选：`detect_skill_structure` 及 `source_add` 的探测成功/
//! 失败臂——硬编码 `https://api.github.com` / `raw.githubusercontent.com`
//! 无注入 seam，测试触碰即真外网请求（见最终报告第 4 节）。

use super::*;
use std::io::Write;
use std::sync::Arc;

#[cfg(windows)]
#[tokio::test]
async fn review_nov02_old_aged_skill_survives_failed_force_update() {
    use std::os::windows::fs::OpenOptionsExt;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write_clawhub_config(dir.path(), &server.uri(), true);
    let skill = dir.path().join("skills/old-aged");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "# original").unwrap();
    let handle = std::fs::OpenOptions::new()
        .access_mode(0x100)
        .custom_flags(0x02000000)
        .open(&skill)
        .unwrap();
    handle
        .set_times(
            std::fs::FileTimes::new().set_modified(
                std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600),
            ),
        )
        .unwrap();
    drop(handle);
    let result = SkillsHandler::new()
        .install(
            &serde_json::json!({"slug":"old-aged","registry":"clawhub","force":true}),
            &dir.path().to_string_lossy(),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(
        std::fs::read_to_string(skill.join("SKILL.md")).unwrap(),
        "# original"
    );
    println!("REVIEW aged_skill_update={result:?} original_restored=true");
}

// （复评）回归锁：并发安装的恢复式清扫必须跳过 in-flight
// 备份（登记表识别），无关安装失败也不得把别的在途更新回滚掉。缺陷形态
// （清扫时机只有注释约定、无代码强制）：无关/非法安装先跑恢复式清扫 →
// 把刚建的新备份误判遗孤搬回原位 → 在途 force 更新被毁、旧版回魂。
// 现在：守卫构造即登记（先行于备份 rename），清扫跳过在册条目——无关
// 安装各自失败，在途更新照常完成。
#[tokio::test]
async fn review_nov02_unrelated_install_does_not_adopt_inflight_backup() {
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    // live-skill：getBySlug 正常 + ZIP 下载延迟 2s（拉长在途窗口供断言）。
    Mock::given(method("POST")).and(path("/api/query"))
        .and(body_partial_json(serde_json::json!({
            "path": "skills:getBySlug", "args": {"slug": "live-skill"}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            convex_ok(serde_json::json!({
                "owner":{"handle":"alice"},
                "skill":{"slug":"live-skill","displayName":"Live","summary":"new","stats":{"downloads":0.0}},
                "latestVersion":{"version":"2.0.0"},"resolvedSlug":""
            })))).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/download"))
        .and(query_param("slug", "live-skill"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "application/zip")
                .set_body_bytes(zip_with(&[(
                    "live-skill/SKILL.md",
                    "# New skill\nnew version",
                )]))
                .set_delay(std::time::Duration::from_secs(2)),
        )
        .mount(&server)
        .await;
    // other-skill：getBySlug 报错——失败发生在恢复式清扫**之后**的安装
    // 阶段，保证无关请求真实经过清扫这一步，回归锁才咬得住「跳过」行为。
    Mock::given(method("POST"))
        .and(path("/api/query"))
        .and(body_partial_json(serde_json::json!({
            "path": "skills:getBySlug", "args": {"slug": "other-skill"}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "error", "value": null, "errorMessage": "db down"
        })))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write_clawhub_config(dir.path(), &server.uri(), true);
    let old = dir.path().join("skills/live-skill/SKILL.md");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, "# Original working skill").unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    let first_ws = ws.clone();
    let first = tokio::spawn(async move {
        SkillsHandler::new()
            .install(
                &serde_json::json!({"slug":"live-skill","registry":"clawhub","force":true}),
                &first_ws,
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .any(|r| r.method.as_str() == "GET")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // 备份 rename 先于下载（守卫已登记，目标已挪走）。
    assert!(
        !old.exists(),
        "backup rename should have moved the old dir away"
    );

    // 关键断言：无关安装（registry 合法、失败发生在清扫之后的 getBySlug）
    // 不得收编在途备份——目标缺席保持缺席，备份原样留在回滚根。
    let second = SkillsHandler::new()
        .install(
            &serde_json::json!({"slug":"other-skill","registry":"clawhub"}),
            &ws,
        )
        .await;
    assert!(second.is_err());
    assert!(
        !old.exists(),
        "unrelated request prematurely restores active backup"
    );
    let rb = dir.path().join(".skill-rollback");
    let backups: Vec<String> = std::fs::read_dir(&rb)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("live-skill.old-"))
        .collect();
    assert_eq!(
        backups.len(),
        1,
        "in-flight backup must stay untouched: {backups:?}"
    );

    // 在途更新照常完成：新版本落位，备份被消费（登记随守卫 Drop 注销）。
    let outcome = first.await.unwrap();
    println!("REVIEW unrelated_install={second:?} live_update={outcome:?}");
    assert!(
        outcome.is_ok(),
        "in-flight update must complete: {outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&old).unwrap(),
        "# New skill\nnew version"
    );
}

// （复核）回归锁：force 更新失败必须保留已装技能。
// 旧形态「先卸后验源」——registry 名不存在时旧目录已被删（可用技能被
// 销毁）。现在：registry 预检在动旧目录**之前**报错，旧目录原样保留。
#[tokio::test]
async fn r6_force_update_failed_source_keeps_installed_skill() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("skills/review-existing");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let old = skill_dir.join("SKILL.md");
    let old_content = "# Existing working skill\nKeep me on failed update.\n";
    std::fs::write(&old, old_content).unwrap();

    let result = SkillsHandler::new()
        .install(
            &serde_json::json!({
                "slug": "review-existing",
                "registry": "review-no-such-registry",
                "force": true
            }),
            &dir.path().to_string_lossy(),
        )
        .await;

    // 源不存在诚实报错（预检语义不变）。
    let error = result.unwrap_err();
    assert!(error.contains("不存在"), "err: {error}");

    // 旧技能必须原样保留（内容逐字节一致，不是残留半态）。
    assert!(
        old.exists(),
        "failed force-update must keep the installed skill"
    );
    assert_eq!(std::fs::read_to_string(&old).unwrap(), old_content);

    // 无备份残留（预检失败发生在备份之前）。
    let staging = dir.path().join(".skill-staging");
    if staging.exists() {
        let leftovers: Vec<_> = std::fs::read_dir(&staging)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            leftovers.is_empty(),
            "no backup leftovers expected: {leftovers:?}"
        );
    }
}

// 回归锁②：备份-回滚臂——装失败（GitHub 下载路径，语法合法但源不可达）
// 时旧目录从备份原样复位。
#[tokio::test]
async fn r6_force_update_install_failure_restores_backup() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("skills/review-restore");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let old = skill_dir.join("SKILL.md");
    let old_content = "# Existing working skill\nRestore me on failed install.\n";
    std::fs::write(&old, old_content).unwrap();

    // repo 语法合法（预检通过）→ 进入备份 → GitHub 网络面失败 → 回滚。
    // 例程禁外网：指向保留域名的不可达端点（example.invalid 不解析）。
    let result = SkillsHandler::new()
        .install(
            &serde_json::json!({
                "slug": "review-restore",
                "repo": "acme/review-restore",
                "force": true
            }),
            &dir.path().to_string_lossy(),
        )
        .await;

    // 安装失败诚实报错（网络错误形态随环境，不做精确匹配）。
    assert!(result.is_err(), "unreachable source must fail");

    // 旧技能从备份原样复位。
    assert!(old.exists(), "failed install must restore the backup");
    assert_eq!(std::fs::read_to_string(&old).unwrap(), old_content);

    // 备份已回滚消化（`.skill-rollback/` 与 `.skill-staging/` 均无遗留）。
    // 备份根从 staging 迁到 rollback（staging 24h 一刀切
    // 清扫会在回滚消费前删掉继承旧 mtime 的备份）。
    for root_name in [".skill-staging", ".skill-rollback"] {
        let staging = dir.path().join(root_name);
        if staging.exists() {
            let leftovers: Vec<_> = std::fs::read_dir(&staging)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            assert!(
                leftovers.is_empty(),
                "backup must be consumed by rollback: {leftovers:?}"
            );
        }
    }
}

// 回归锁：取消窗口——force 更新在「备份已挪走、新版未
// 落位」窗口内被取消（future drop）时，Drop guard 必须把备份复位回原位，
// 旧版本零丢失；备份根留在 `.skill-rollback/`（staging 清扫器射程外）。
#[tokio::test]
async fn r118_cancelled_force_update_restores_backup_via_drop_guard() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(30)))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write_clawhub_config(dir.path(), &server.uri(), true);
    let old = dir.path().join("skills/review-cancel/SKILL.md");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    let old_content = "# working old skill";
    std::fs::write(&old, old_content).unwrap();
    let ws = dir.path().to_string_lossy().to_string();

    let task = tokio::spawn(async move {
        SkillsHandler::new()
            .install(
                &serde_json::json!({"slug": "review-cancel", "registry": "clawhub", "force": true}),
                &ws,
            )
            .await
    });
    // 等进入网络 await（此时备份 rename 已发生——它在 install() 之前）。
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if !server.received_requests().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    // 取消窗口：旧版本被 guard 复位回原位，备份根清空。
    assert!(
        old.exists(),
        "cancel must restore the backup to the original path"
    );
    assert_eq!(std::fs::read_to_string(&old).unwrap(), old_content);
    let rollback_root = dir.path().join(".skill-rollback");
    let leftover = if rollback_root.exists() {
        std::fs::read_dir(&rollback_root).unwrap().count()
    } else {
        0
    };
    assert_eq!(
        leftover, 0,
        "backup must be consumed by the drop-guard restore"
    );
}

// helpers

/// 把 clawhub 三 URL 指向 wiremock 服务器的 config.skills.json 写进工作区。
fn write_clawhub_config(ws: &std::path::Path, server_uri: &str, enabled: bool) {
    let cfg_dir = ws.join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg = serde_json::json!({
        "clawhub": {
            "enabled": enabled,
            "base_url": server_uri,
            "convex_url": server_uri,
            "convex_site_url": server_uri,
        },
        // BUG-20261114-034：ModelScope 缺省已启用（与 Dashboard 面收敛）——
        // 本 helper 的意图是「wiremock 限定的 ClawHub 单源」，显式关掉 ModelScope
        // 保证测试密闭（不打真实 modelscope.cn）。
        "modelscope": { "enabled": false },
        // 2026-11-16：出厂源 disabled 同名条目压制 from_config 合流——否则
        // search 路径会带真实 api.github.com 出厂源（CI 可达 → 拉回真数据 /
        // 限流 = 非密闭）。
        // 注意 name/repo 无 serde default（必填）——缺 repo 会让整份
        // RegistryConfig 解析失败静默回落 default（clawhub 配置全丢）。
        "github_sources": [ { "name": "nemesisbot", "repo": "276793422/NemesisBot", "enabled": false } ]
    });
    std::fs::write(
        ws.join("config/config.skills.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
}

fn zip_with(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let options = zip::write::SimpleFileOptions::default();
        for (name, content) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }
    buf
}

/// convex getBySlug 成功响应体。
fn convex_ok(value: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "status": "success", "value": value })
}

/// learn 测试用的最小 RequestContext（可注入 inbound_tx）。
fn learn_ctx(
    ws: &std::path::Path,
    inbound_tx: Option<
        tokio::sync::mpsc::UnboundedSender<crate::websocket_handler::IncomingMessage>,
    >,
) -> RequestContext {
    use crate::api_handlers::AppState;
    use crate::events::EventHub;
    use crate::session::SessionManager;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

    let ws_str = ws.to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws_str.clone()),
        home: Some(ws_str.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new(String::new())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx,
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
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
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
    });
    RequestContext {
        session_id: "s10-session".to_string(),
        chat_id: "s10-chat".to_string(),
        workspace: Some(ws_str),
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

// parse_github_url 全臂

#[test]
fn parse_github_url_https_http_git_suffix_and_shorthand() {
    let (o, r) = parse_github_url("https://github.com/user/repo").unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("user", "repo"));

    // http scheme
    let (o, r) = parse_github_url("http://github.com/user/repo2").unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("user", "repo2"));

    // .git 后缀剥离 + 尾部斜杠
    let (o, r) = parse_github_url("https://github.com/user/repo3.git/").unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("user", "repo3"));

    // git@ SSH 形式（含.git）
    let (o, r) = parse_github_url("git@github.com:user/repo4.git").unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("user", "repo4"));

    // owner/repo shorthand
    let (o, r) = parse_github_url("user/repo5").unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("user", "repo5"));

    // 前后空白被 trim
    let (o, r) = parse_github_url("  user/repo6  ").unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("user", "repo6"));
}

#[test]
fn parse_github_url_rejects_owner_only_and_spacey() {
    // 只有 owner 没有两段 → Err。原实现前缀命中后掉进
    // shorthand 分支产出 ("https:", "/github.com/onlyowner") 垃圾解析，
    // 现在直接报 URL 解析错误。
    let err = parse_github_url("https://github.com/onlyowner").unwrap_err();
    assert!(err.contains("无法解析 URL"), "err: {err}");
    let err = parse_github_url("http://github.com/onlyowner").unwrap_err();
    assert!(err.contains("无法解析 URL"), "err: {err}");

    // shorthand 只有 owner
    assert!(parse_github_url("onlyowner").is_err());
    // 带空格 → 不走 shorthand
    assert!(parse_github_url("has space/x").is_err());
    // 空字符串
    assert!(parse_github_url("").is_err());
    // 非 github host 的完整 URL 走 shorthand：两段非空 → Ok（str 拆分，
    // 既有宽松设计，测试钉住）
    let (o, r) = parse_github_url("https://gitlab.com/a/b").unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("https:", "/gitlab.com/a/b"));
}

// load_registry_config 三臂

#[test]
fn load_registry_config_missing_corrupt_and_valid_arms() {
    let dir = tempfile::tempdir().unwrap();

    // 1) 文件缺失 → default（clawhub 未启用）
    let cfg = load_registry_config(&dir.path().join("nope/config.skills.json"));
    assert!(!cfg.clawhub.enabled);
    assert!(cfg.github_sources.is_empty());

    // 2) 文件损坏 → default
    let p = dir.path().join("config.skills.json");
    std::fs::write(&p, "{not json").unwrap();
    let cfg = load_registry_config(&p);
    assert!(!cfg.clawhub.enabled);

    // 3) 合法文件 → 值透传
    std::fs::write(
        &p,
        r#"{"clawhub":{"enabled":true,"base_url":"http://x","convex_url":"http://y"}}"#,
    )
    .unwrap();
    let cfg = load_registry_config(&p);
    assert!(cfg.clawhub.enabled);
    assert_eq!(cfg.clawhub.base_url, "http://x");
    assert_eq!(cfg.clawhub.convex_url, "http://y");
}

// load_registry_config BOM 臂（BUG-20261116-044）：记事本「带 BOM 的
// UTF-8」保存形态必须仍解析成功——裸 read_to_string 会 parse 失败 →
// 静默落 default → 用户添加的 registry 源全部丢失。

#[test]
fn load_registry_config_bom_prefix_still_parsed() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.skills.json");
    std::fs::write(
        &p,
        format!(
            "\u{feff}{}",
            r#"{"clawhub":{"enabled":true,"base_url":"http://bom","convex_url":"http://bomc"}}"#
        ),
    )
    .unwrap();
    let cfg = load_registry_config(&p);
    assert!(cfg.clawhub.enabled, "BOM 前缀不得吞掉用户 registry 配置");
    assert_eq!(cfg.clawhub.base_url, "http://bom");
    assert_eq!(cfg.clawhub.convex_url, "http://bomc");
}

// load_main_skills_config Result 语义（BUG-20261217-033）：缺文件/缺段 =
// Ok(None)/Ok(段)，磁盘读失败 = Err（调用方据此拒绝安装）。注：web 测试
// 进程无 global store，live 臂恒 None → 落磁盘臂（生产 gateway 装 live
// store，读失败保最后已知好值——keep-last 语义见函数头注释）。

#[test]
fn load_main_skills_config_missing_section_broken_and_valid_arms() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_string_lossy().to_string();

    // 1) 文件缺失 → Ok(None)（按 installer 默认走）
    assert!(load_main_skills_config(&home).unwrap().is_none());

    // 2) 缺段 → Ok(None)
    std::fs::write(dir.path().join("config.json"), r#"{"agents": {}}"#).unwrap();
    assert!(load_main_skills_config(&home).unwrap().is_none());

    // 3) 带段 → Ok(Some)
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"skills": {"allow_unsigned": false, "min_age_days": 3}}"#,
    )
    .unwrap();
    let skills = load_main_skills_config(&home).unwrap().expect("段在场");
    assert!(!skills.allow_unsigned);
    assert_eq!(skills.min_age_days, 3);

    // 4) 在场但损坏 → Err（BUG-20261217-033 主语义：含路径）
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"skills": {"allow_unsigned"#,
    )
    .unwrap();
    let err = load_main_skills_config(&home).unwrap_err();
    assert!(err.contains("读取失败"), "err: {err}");
    assert!(err.contains("config.json"), "err 带路径: {err}");
}

// learn 三态

#[tokio::test]
async fn learn_without_bridge_and_with_dead_channel_error() {
    let dir = tempfile::tempdir().unwrap();

    // 1) inbound_tx 缺失
    let ctx = learn_ctx(dir.path(), None);
    let err = SkillsHandler::new()
        .handle_cmd(
            "learn",
            Some(serde_json::json!({ "source": "some doc text" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert_eq!(err, "agent chat bridge is not available");

    // 2) 通道已关闭（rx 被 drop）→ send 失败
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    drop(rx);
    let ctx = learn_ctx(dir.path(), Some(tx));
    let err = SkillsHandler::new()
        .handle_cmd(
            "learn",
            Some(serde_json::json!({ "source": "some doc text" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert_eq!(err, "failed to enqueue learn request");

    // 3) 缺 source 字段
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = learn_ctx(dir.path(), Some(tx));
    let err = SkillsHandler::new()
        .handle_cmd("learn", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("source"), "err: {err}");
}

#[tokio::test]
async fn learn_success_enqueues_prompt_with_source_and_name_hint() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = learn_ctx(dir.path(), Some(tx));

    let payload = SkillsHandler::new()
        .handle_cmd(
            "learn",
            Some(serde_json::json!({
                "source": "THE-SOURCE-DOC for distillation",
                "name": "my-skill"
            })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(payload["status"], "started");
    assert_eq!(payload["chat_id"], "s10-chat");

    let incoming = rx.try_recv().unwrap();
    assert_eq!(incoming.session_id, "s10-session");
    assert_eq!(incoming.sender_id, "s10-session"); // sender = session
    assert_eq!(incoming.chat_id, "s10-chat");
    assert!(incoming.content.contains("THE-SOURCE-DOC"));
    assert!(
        incoming.content.contains("'my-skill'"),
        "name hint embedded"
    );
    assert!(incoming.content.contains("learn"));

    // 无 name → prompt 不含 hint 片段
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel();
    let ctx2 = learn_ctx(dir.path(), Some(tx2));
    SkillsHandler::new()
        .handle_cmd(
            "learn",
            Some(serde_json::json!({ "source": "plain source" })),
            &ctx2,
        )
        .await
        .unwrap();
    let incoming2 = rx2.try_recv().unwrap();
    assert!(incoming2.content.contains("plain source"));
    assert!(!incoming2.content.contains("as the skill name"));
}

// source_add：重名拒绝臂（无网络——dup 检查先于 spawn_blocking 探测）

#[tokio::test]
async fn source_add_duplicate_name_rejected_before_detection() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let cfg_dir = ws.join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    // 预置一个名为 duprepo 的 github 源
    std::fs::write(
        ws.join("config/config.skills.json"),
        r#"{"github_sources":[{"name":"duprepo","repo":"someone/duprepo","enabled":true}]}"#,
    )
    .unwrap();

    let err = SkillsHandler::new()
        .source_add(
            &ws.to_string_lossy(),
            &serde_json::json!({ "url": "https://github.com/user/duprepo" }),
        )
        .await
        .unwrap_err();
    assert_eq!(err, "源 'duprepo' 已存在");
}

// ClawHub 网络臂（wiremock 假 ClawHub）

#[tokio::test]
async fn search_ok_via_wiremock_marks_installed() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_clawhub_config(ws, &server.uri(), true);
    // 本地装了一个同名 skill → installed 标记为 true
    std::fs::create_dir_all(ws.join("skills/s10-skill")).unwrap();

    Mock::given(method("GET"))
        .and(path("/api/search"))
        .and(query_param("q", "anything"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {"score": 4.0, "slug": "s10-skill", "displayName": "S10 Skill", "summary": "Test summary"},
                {"score": 0.5, "slug": "other-skill", "displayName": "Other", "summary": "Not installed"}
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let r = SkillsHandler::new()
        .search("anything", &ws.to_string_lossy())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["query"], "anything");
    let results = r["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    // score>1 归一化 4.0/5.0 = 0.8
    assert_eq!(results[0]["slug"], "s10-skill");
    assert_eq!(results[0]["name"], "S10 Skill");
    assert_eq!(results[0]["source"], "clawhub");
    assert_eq!(results[0]["installed"], true);
    assert_eq!(results[1]["slug"], "other-skill");
    assert_eq!(results[1]["installed"], false);
}

#[tokio::test]
async fn search_registry_failure_maps_chinese_prefix() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    write_clawhub_config(dir.path(), &server.uri(), true);

    // 唯一源返回 500 → search_all 全失败 → “搜索失败:...”
    Mock::given(method("GET"))
        .and(path("/api/search"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let err = SkillsHandler::new()
        .search("q", &dir.path().to_string_lossy())
        .await
        .unwrap_err();
    assert!(err.starts_with("搜索失败"), "err: {err}");
    assert!(err.contains("500"), "err: {err}");
}

#[tokio::test]
async fn browse_ok_returns_items_next_cursor_and_installed() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_clawhub_config(ws, &server.uri(), true);
    std::fs::create_dir_all(ws.join("skills/known-skill")).unwrap();

    // 默认参数：registry=clawhub sort=trending limit=20；cursor 透传
    Mock::given(method("GET"))
        .and(path("/api/v1/skills"))
        .and(query_param("sort", "trending"))
        .and(query_param("limit", "20"))
        .and(query_param("cursor", "page2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [
                {"slug": "known-skill", "displayName": "Known", "summary": "s1", "stats": {"downloads": 7.0}},
                {"slug": "fresh-skill", "displayName": "Fresh", "summary": "s2", "stats": {"downloads": 0.0}}
            ],
            "nextCursor": "page3"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let r = SkillsHandler::new()
        .browse(
            // 不传 registry/sort/limit → 默认；cursor 显式给
            &serde_json::json!({ "cursor": "page2" }),
            &ws.to_string_lossy(),
        )
        .await
        .unwrap()
        .unwrap();
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["slug"], "known-skill");
    assert_eq!(items[0]["downloads"], 7);
    assert_eq!(items[0]["installed"], true);
    assert_eq!(items[1]["installed"], false);
    assert_eq!(r["next_cursor"], "page3");
}

#[tokio::test]
async fn shop_detail_ok_and_convex_error_arms() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // 1) Ok 臂：convex 返回完整 detail
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_clawhub_config(ws, &server.uri(), true);
    std::fs::create_dir_all(ws.join("skills/detail-skill")).unwrap();

    Mock::given(method("POST"))
        .and(path("/api/query"))
        .and(body_partial_json(serde_json::json!({
            "path": "skills:getBySlug",
            "args": {"slug": "detail-skill"}
        })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(convex_ok(serde_json::json!({
                "owner": {"handle": "alice"},
                "skill": {"slug": "detail-skill", "displayName": "Detail",
                          "summary": "Sum", "stats": {"downloads": 100.0}},
                "latestVersion": {"version": "1.2.0"},
                "resolvedSlug": ""
            }))),
        )
        .expect(1)
        .mount(&server)
        .await;

    let r = SkillsHandler::new()
        .shop_detail("clawhub", "detail-skill", &ws.to_string_lossy())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["slug"], "detail-skill");
    assert_eq!(r["name"], "Detail");
    assert_eq!(r["version"], "1.2.0");
    assert_eq!(r["registry"], "clawhub");
    assert_eq!(r["author"], "alice");
    assert_eq!(r["downloads"], 100);
    assert_eq!(r["installed"], true);

    // 2) convex error → “获取详情失败: convex error:...”（不走 GitHub 回退）
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    write_clawhub_config(dir.path(), &server.uri(), true);
    Mock::given(method("POST"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "error", "value": null, "errorMessage": "db down"
        })))
        .mount(&server)
        .await;

    let err = SkillsHandler::new()
        .shop_detail("clawhub", "whatever", &dir.path().to_string_lossy())
        .await
        .unwrap_err();
    assert!(err.starts_with("获取详情失败"), "err: {err}");
    assert!(err.contains("db down"), "err: {err}");
}

#[tokio::test]
async fn shop_code_ok_via_file_api() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    write_clawhub_config(dir.path(), &server.uri(), true);

    Mock::given(method("GET"))
        .and(path("/api/v1/skills/code-skill/file"))
        .and(query_param("path", "SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("# Code Skill\n\nbody"))
        .expect(1)
        .mount(&server)
        .await;

    let r = SkillsHandler::new()
        .shop_code("clawhub", "code-skill", &dir.path().to_string_lossy())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["slug"], "code-skill");
    assert_eq!(r["filename"], "SKILL.md");
    assert!(r["code"].as_str().unwrap().contains("# Code Skill"));
}

#[tokio::test]
async fn install_ok_downloads_zip_and_extracts() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_clawhub_config(ws, &server.uri(), true);

    // 1) convex getBySlug → owner + version
    Mock::given(method("POST"))
        .and(path("/api/query"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(convex_ok(serde_json::json!({
                "owner": {"handle": "alice"},
                "skill": {"slug": "zip-skill", "displayName": "Zip",
                          "summary": "zipped", "stats": {"downloads": 0.0}},
                "latestVersion": {"version": "2.0.0"},
                "resolvedSlug": ""
            }))),
        )
        // 安装走 SkillInstaller 漏斗：getBySlug 会被下载与 published_at
        // 元数据两路各取一次，不钉精确次数。
        .mount(&server)
        .await;

    // 2) ZIP 下载（真实 ZIP 字节，顶层目录会被拍平）
    let zip = zip_with(&[("zip-skill/SKILL.md", "# Zip Skill\nhello")]);
    Mock::given(method("GET"))
        .and(path("/api/v1/download"))
        .and(query_param("slug", "zip-skill"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "application/zip")
                .set_body_bytes(zip),
        )
        .mount(&server)
        .await;

    let r = SkillsHandler::new()
        .install(
            &serde_json::json!({ "registry": "clawhub", "slug": "zip-skill" }),
            &ws.to_string_lossy(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["installed"], true);
    assert_eq!(r["slug"], "zip-skill");
    assert_eq!(r["version"], "2.0.0");
    assert_eq!(r["is_malware_blocked"], false);
    assert_eq!(r["summary"], "zipped");
    // 解压落地（顶层目录拍平）
    let skill_md = ws.join("skills/zip-skill/SKILL.md");
    assert!(skill_md.exists(), "SKILL.md must be extracted");
    assert!(
        std::fs::read_to_string(skill_md)
            .unwrap()
            .contains("Zip Skill")
    );
}

#[tokio::test]
async fn install_convex_error_maps_chinese_prefix() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // convex error → download_and_install 在 ZIP/GitHub 之前就 Err，
    // 不会触发 GitHub 回退（无真外网请求）。
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    write_clawhub_config(dir.path(), &server.uri(), true);

    Mock::given(method("POST"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "error", "value": null, "errorMessage": "no such skill"
        })))
        .mount(&server)
        .await;

    let err = SkillsHandler::new()
        .install(
            &serde_json::json!({ "registry": "clawhub", "slug": "ghost-skill" }),
            &dir.path().to_string_lossy(),
        )
        .await
        .unwrap_err();
    assert!(err.starts_with("安装失败"), "err: {err}");
    assert!(err.contains("no such skill"), "err: {err}");
}

// installed() 列表顺序契约锁 ---

#[test]
fn bug279_installed_skills_sorted_by_name() {
    // read_dir 顺序是平台实现细节——列表直回前端而前端无客户端排序，
    // 已装技能面板顺序跨平台不稳定。显式排序钉死（NTFS 本就字典序，
    // 本测是契约锁；ext4 哈希序平台是真回归网）。
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_string_lossy().to_string();
    // 刻意非字典序创建：创建序不代表输出序。
    for name in ["zeta", "alpha"] {
        let skill_dir = dir.path().join("skills").join(name);
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("# {} skill\nUse {}.\n", name, name),
        )
        .unwrap();
    }

    let result = SkillsHandler::new().installed(&workspace).unwrap().unwrap();
    let skills = result["skills"].as_array().unwrap();
    let names: Vec<&str> = skills.iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["alpha", "zeta"]);
}

// BUG-20261124-013：钉住运行时面的失败形态（写入闸防的就是它）——任一数值
// 字段负数 → serde 对 usize/u64 解析失败 → load_registry_config 回落
// default（现在带 warn，不再是纯静默）。负数来源=Dashboard 面
// SkillsFullConfig 全 i64 字段（写入闸 BUG-20261124-013 已挡，存量毒值
// 兜底面在此定性）。
#[test]
fn load_registry_config_negative_numeric_falls_back_default() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.skills.json");
    std::fs::write(
        &p,
        r#"{"clawhub":{"enabled":true,"base_url":"http://x"},"max_concurrent_searches":-1}"#,
    )
    .unwrap();
    let cfg = load_registry_config(&p);
    assert!(
        !cfg.clawhub.enabled,
        "poisoned file must fall back to default"
    );
    assert!(cfg.github_sources.is_empty());
}

// ---------------------------------------------------------------------------
// BUG-20261204-035 回归锁：installed() 枚举面链接条目不透读（028 口径在
// 本实现的收编）——junction 过 `path.is_dir()`（跟随）后
// `get_skill_metadata` 直读界外 SKILL.md frontmatter 曾回灌 WSAPI 响应。
// ---------------------------------------------------------------------------

/// junction 免提权降级链（028 fs/tests.rs make_dir_link 同形）。
#[cfg(windows)]
fn make_dir_link_r3970(target: &std::path::Path, link: &std::path::Path) {
    use std::os::windows::fs::symlink_dir;
    if symlink_dir(target, link).is_ok() {
        return;
    }
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("spawn cmd mklink");
    assert!(
        out.status.success(),
        "创建 junction 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn make_dir_link_r3970(target: &std::path::Path, link: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn installed_skips_link_entries_without_reading_target() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(workspace.join("skills").join("real")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        workspace.join("skills").join("real").join("SKILL.md"),
        "---\nname: real\ndescription: ok\n---\nbody",
    )
    .unwrap();
    std::fs::write(
        outside.join("SKILL.md"),
        "---\nname: evilj\ndescription: LEAKMARK-TOPSECRET\n---\nx",
    )
    .unwrap();
    make_dir_link_r3970(&outside, &workspace.join("skills").join("evilj"));

    let result = SkillsHandler::new()
        .installed(&workspace.to_string_lossy())
        .unwrap()
        .unwrap();
    let skills = result["skills"].as_array().unwrap();
    let names: Vec<&str> = skills.iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert!(
        !names.contains(&"evilj"),
        "junction 条目不得入列（枚举面不透读）: {names:?}"
    );
    assert!(names.contains(&"real"), "真实技能不受影响: {names:?}");
    let raw = serde_json::to_string(&result).unwrap();
    assert!(
        !raw.contains("LEAKMARK"),
        "界外 SKILL.md frontmatter 不得回灌 WSAPI 响应: {raw}"
    );
}

/// BUG-20261213-039 回归锁：GitHub 探测 URL 构造必须 percent-encoding
/// （owner/repo 来自用户源 URL 解析，`#`/`?` 裸插值沦为 fragment/query
/// 分隔符指向错误资源——BUG-20261113-162 同族 web handler 旁路）。
#[test]
fn github_detect_urls_percent_encode_user_segments() {
    // `#` 沦为 fragment 分隔符的形态
    assert_eq!(
        super::github_contents_base_url("owner", "repo#x"),
        "https://api.github.com/repos/owner/repo%23x/contents"
    );
    // `?` 沦为 query 分隔符的形态
    assert_eq!(
        super::github_raw_index_url("o", "r?y", "main"),
        "https://raw.githubusercontent.com/o/r%3Fy/main/skills.json"
    );
    // 空格 / 非 ASCII（UTF-8 字节序）
    assert_eq!(
        super::github_contents_base_url("a b", "用户/r"),
        // repo 尾段含 / 必须 component 编码（%2F→服务端 404 诚实拒绝）：
        // 裸 / 会把请求改道到另一真实仓库的目录列表（162 危险形态）
        "https://api.github.com/repos/a%20b/%E7%94%A8%E6%88%B7%2Fr/contents"
    );
    // 正常 slug 直通
    assert_eq!(
        super::github_contents_base_url("anthropics", "skills"),
        "https://api.github.com/repos/anthropics/skills/contents"
    );
}
