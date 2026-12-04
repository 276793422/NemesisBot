use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::projects::{
    BRIDGE_TEST_LOCK, ProjectInfo, ProjectsBridge, set_projects_bridge_for_test,
};
use crate::session::{AuthMethod, SessionManager};
use crate::ws_router::ModuleHandler;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;
use tempfile::TempDir;

/// 搭一个最小补全测试工作区：顶层文件 + 子目录 + 被忽略目录 + 含空白名。
fn setup_workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path();
    std::fs::write(ws.join("alpha.txt"), "a").unwrap();
    std::fs::write(ws.join("beta.rs"), "b").unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src").join("main.rs"), "m").unwrap();
    std::fs::write(ws.join("src").join("util.rs"), "u").unwrap();
    // 共享忽略表里的运行时目录（补全必须不可）。
    std::fs::create_dir_all(ws.join("node_modules").join("dep")).unwrap();
    std::fs::write(ws.join("node_modules").join("dep").join("index.js"), "x").unwrap();
    std::fs::create_dir_all(ws.join("logs")).unwrap();
    std::fs::write(ws.join("logs").join("app.log"), "l").unwrap();
    // 含空白的文件名（@token 语义敲不出来）。
    std::fs::write(ws.join("my file.txt"), "w").unwrap();
    tmp
}

fn complete(ws: &TempDir, prefix: &str) -> (Vec<String>, bool) {
    let h = FsHandler::new();
    let v = h
        .complete_path_in(ws.path().to_str().unwrap(), prefix)
        .unwrap();
    let paths = v["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect();
    (paths, v["truncated"].as_bool().unwrap())
}

#[test]
fn test_empty_prefix_lists_top_level() {
    let ws = setup_workspace();
    let (paths, truncated) = complete(&ws, "");
    assert!(!truncated);
    assert!(paths.contains(&"alpha.txt".to_string()), "{:?}", paths);
    assert!(paths.contains(&"beta.rs".to_string()), "{:?}", paths);
    assert!(paths.contains(&"src/".to_string()), "{:?}", paths);
}

#[test]
fn test_prefix_matches_dir_and_children() {
    let ws = setup_workspace();
    let (paths, _) = complete(&ws, "src");
    assert!(paths.contains(&"src/".to_string()), "{:?}", paths);
    assert!(paths.contains(&"src/main.rs".to_string()), "{:?}", paths);
    assert!(paths.contains(&"src/util.rs".to_string()), "{:?}", paths);
    assert!(!paths.iter().any(|p| p.starts_with("alpha")), "{:?}", paths);
}

#[test]
fn test_basename_match_without_dir() {
    let ws = setup_workspace();
    let (paths, _) = complete(&ws, "main.rs");
    assert_eq!(paths, vec!["src/main.rs".to_string()]);
}

#[test]
fn test_case_insensitive() {
    let ws = setup_workspace();
    let (paths, _) = complete(&ws, "MAIN");
    assert!(paths.contains(&"src/main.rs".to_string()), "{:?}", paths);
}

#[test]
fn test_subdir_partial_prefix() {
    let ws = setup_workspace();
    let (paths, _) = complete(&ws, "src/ma");
    assert_eq!(paths, vec!["src/main.rs".to_string()]);
}

#[test]
fn test_ignored_dirs_and_files_never_listed() {
    let ws = setup_workspace();
    let (paths, _) = complete(&ws, "");
    assert!(
        !paths.iter().any(|p| p.contains("node_modules")),
        "{:?}",
        paths
    );
    assert!(!paths.iter().any(|p| p.contains("logs/")), "{:?}", paths);
    assert!(!paths.iter().any(|p| p.contains("app.log")), "{:?}", paths);
}

#[test]
fn test_whitespace_names_skipped() {
    let ws = setup_workspace();
    let (paths, _) = complete(&ws, "my");
    assert!(paths.is_empty(), "{:?}", paths);
}

#[test]
fn test_cap_twenty_and_truncated_flag() {
    let ws = TempDir::new().unwrap();
    let many = ws.path().join("many");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..25 {
        std::fs::write(many.join(format!("f{:02}.txt", i)), "x").unwrap();
    }
    let h = FsHandler::new();
    let v = h
        .complete_path_in(ws.path().to_str().unwrap(), "many/")
        .unwrap();
    assert_eq!(v["paths"].as_array().unwrap().len(), MAX_COMPLETIONS);
    assert!(v["truncated"].as_bool().unwrap());
}

#[test]
fn test_nonexistent_workspace_errors() {
    let h = FsHandler::new();
    let err = h
        .complete_path_in("Z:/definitely/not/here", "x")
        .unwrap_err();
    assert!(err.contains("workspace not found"), "{}", err);
}

// handle_cmd 层（RequestContext 直构；build_state 形态同 memory/s10b_tests）

fn build_state(ws: &str) -> AppState {
    AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.to_string()),
        home: Some(ws.to_string()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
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
        chat_secret_store: std::sync::Arc::new(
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
    }
}

fn ctx_with_workspace(ws: &TempDir) -> RequestContext {
    let ws_str = ws.path().to_string_lossy().into_owned();
    let state = Arc::new(build_state(&ws_str));
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "web:test".to_string(),
        workspace: Some(ws_str.clone()),
        home: Some(ws_str),
        state,
        auth_method: AuthMethod::default(),
    }
}

#[tokio::test]
async fn test_handle_cmd_complete_path() {
    let ws = setup_workspace();
    let h = FsHandler::new();
    let out = h
        .handle_cmd(
            "complete_path",
            Some(serde_json::json!({ "prefix": "beta" })),
            &ctx_with_workspace(&ws),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["paths"][0], "beta.rs");
}

/// data 缺失 / prefix 非字符串 → 按空前缀兜底（顶层枚举），不报错。
#[tokio::test]
async fn test_handle_cmd_missing_data_defaults_empty_prefix() {
    let ws = setup_workspace();
    let h = FsHandler::new();
    let out = h
        .handle_cmd("complete_path", None, &ctx_with_workspace(&ws))
        .await
        .unwrap()
        .unwrap();
    assert!(!out["paths"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_handle_cmd_unknown_cmd_rejected() {
    let ws = setup_workspace();
    let h = FsHandler::new();
    let err = h
        .handle_cmd("nope", None, &ctx_with_workspace(&ws))
        .await
        .unwrap_err();
    assert!(err.contains("unknown command: fs.nope"), "{}", err);
}

#[tokio::test]
async fn test_handle_cmd_requires_workspace() {
    let h = FsHandler::new();
    let state = Arc::new(build_state("/unused"));
    let ctx = RequestContext {
        session_id: "s".to_string(),
        chat_id: "c".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: AuthMethod::default(),
    };
    let err = h.handle_cmd("complete_path", None, &ctx).await.unwrap_err();
    assert!(err.contains("workspace not configured"), "{}", err);
}

#[test]
fn test_module_name() {
    assert_eq!(FsHandler.module_name(), "fs");
}

// fs.tree 目录树（懒展开 / 忽略表 / 500 上限 / 越权拒绝）

fn tree(ws: &TempDir, path: &str, depth: u64) -> serde_json::Value {
    let h = FsHandler::new();
    h.tree_in(ws.path().to_str().unwrap(), path, depth as usize)
        .unwrap()
}

/// 根层列出：忽略表同补全（node_modules/logs 不可）、目录在前文件在后、
/// depth 边界子目录 children=null（懒展开点）、展开的空目录 children=[]。
#[test]
fn tree_root_lists_depth_and_ignore() {
    let ws = setup_workspace();
    // 空目录（展开后应呈 children=[]，非 null）。
    std::fs::create_dir_all(ws.path().join("empty_dir")).unwrap();

    let v = tree(&ws, "", 2);
    assert_eq!(v["path"], "");
    assert_eq!(v["truncated"], false);
    let entries = v["entries"].as_array().unwrap();

    // 目录在前（empty_dir, src），文件在后（alpha.txt, beta.rs）。
    let names: Vec<&str> = entries
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["empty_dir", "src", "alpha.txt", "beta.rs"],
        "{v}"
    );

    let src = entries.iter().find(|e| e["name"] == "src").unwrap();
    assert_eq!(src["type"], "dir");
    // depth=2：src 的子层已展开（非 null）。
    let children = src["children"].as_array().unwrap();
    assert_eq!(children.len(), 2, "{v}");
    assert_eq!(children[0]["path"], "src/main.rs");
    assert_eq!(children[0]["type"], "file");

    // 忽略表同补全：node_modules/logs 永不出现。
    assert!(
        !names
            .iter()
            .any(|n| *n == "node_modules" || *n == "logs" || *n == "my file.txt"),
        "{v}"
    );
}

/// depth=1：所有子目录 children=null（边界未加载）——懒展开请求形态。
#[test]
fn tree_depth_one_marks_children_null() {
    let ws = setup_workspace();
    let v = tree(&ws, "", 1);
    let src = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "src")
        .unwrap();
    assert!(src["children"].is_null(), "{v}");
}

/// 懒展开语义：对子目录再查 {path, depth:1} 得到该层文件。
#[test]
fn tree_lazy_expand_subdir() {
    let ws = setup_workspace();
    let v = tree(&ws, "src", 1);
    assert_eq!(v["path"], "src");
    let names: Vec<&str> = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["main.rs", "util.rs"], "{v}");
}

/// 越权/不存在诚实拒绝：`..` 逃逸、绝对路径（含盘符形态——：join 遇
/// 绝对路径替换整个 root，显式拒绝）、缺失目录。
#[test]
fn tree_rejects_traversal_and_missing() {
    let ws = setup_workspace();
    let h = FsHandler::new();
    let ws_str = ws.path().to_str().unwrap();

    for bad in ["../outside", "src/../../..", ".."] {
        let err = h.tree_in(ws_str, bad, 1).unwrap_err();
        assert!(err.contains("越出 workspace"), "bad={bad} err={err}");
    }
    let err = h.tree_in(ws_str, "src/../..//etc", 1).unwrap_err();
    assert!(err.contains("越出 workspace"), "{err}");

    let err = h.tree_in(ws_str, "no_such_dir", 1).unwrap_err();
    assert!(err.contains("目录不存在"), "{err}");

    let err = h.tree_in("Z:/definitely/not/here", "", 1).unwrap_err();
    assert!(err.contains("workspace not found"), "{err}");
}

/// 回归锁：绝对路径（含 Windows 盘符形态）显式拒绝——
/// `PathBuf::join` 遇绝对路径替换整个 root，此前只拒 `..` 时
/// `fs.tree {path: "C:/Windows"}` 可列举任意目录。盘符形态是 Windows
/// 语义（Unix 上归一化剥前导 `/` 后无绝对形态存活，闸不可达）。
#[test]
fn tree_rejects_absolute_paths() {
    let ws = setup_workspace();
    let h = FsHandler::new();
    let ws_str = ws.path().to_str().unwrap();

    if cfg!(windows) {
        for bad in ["C:/Windows", "C:\\Windows", "c:/windows/system32"] {
            let err = h.tree_in(ws_str, bad, 1).unwrap_err();
            assert!(err.contains("越出 workspace"), "bad={bad} err={err}");
        }
    } else {
        // Unix 同形态输入按相对路径处理（诚实报目录不存在，不越界）。
        let err = h.tree_in(ws_str, "C:/Windows", 1).unwrap_err();
        assert!(err.contains("目录不存在"), "{err}");
    }

    // 相对合法输入不受纵深闸影响（join 恒在 root 下）。
    let v = h.tree_in(ws_str, "src", 1).unwrap();
    assert_eq!(v["path"], "src");
    assert_eq!(v["entries"].as_array().unwrap().len(), 2);
}

/// 条目上限 500（所有层级合计）+ truncated 诚实标记。
#[test]
fn tree_entries_cap_and_truncated() {
    let ws = TempDir::new().unwrap();
    let many = ws.path().join("many");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..MAX_TREE_ENTRIES + 10 {
        std::fs::write(many.join(format!("f{:04}.txt", i)), "x").unwrap();
    }
    let v = tree(&ws, "many", 1);
    assert_eq!(v["truncated"], true, "{v}");
    let entries = v["entries"].as_array().unwrap();
    assert!(entries.len() <= MAX_TREE_ENTRIES, "{}", entries.len());
}

/// handle_cmd 层：默认 depth=3；缺 data 同根查询。
#[tokio::test]
async fn tree_handle_cmd_defaults() {
    let ws = setup_workspace();
    let h = FsHandler::new();
    let ctx = ctx_with_workspace(&ws);

    let out = h.handle_cmd("tree", None, &ctx).await.unwrap().unwrap();
    assert_eq!(out["path"], "");

    let out = h
        .handle_cmd(
            "tree",
            Some(serde_json::json!({ "path": "src", "depth": 1 })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["path"], "src");
    assert_eq!(out["entries"].as_array().unwrap().len(), 2);
}

// fs.open：聊天文件链接打开（决策纯函数面——spawn 臂不进单测）

#[test]
fn openable_extension_whitelist() {
    fn mk(name: &str) -> &Path {
        Path::new(name)
    }
    assert!(is_openable_extension(mk("a.md")));
    assert!(is_openable_extension(mk("REPORT.MD"))); // 大小写不敏感
    assert!(is_openable_extension(mk("x/y/data.json")));
    assert!(is_openable_extension(mk("shot.PNG")));
    for deny in ["evil.bat", "run.cmd", "x.exe", "s.ps1", "m.msi", "noext"] {
        assert!(!is_openable_extension(mk(deny)), "{deny}");
    }
}

/// 包含判定边界：`C:\foo2` 不得命中 `C:\foo`；分隔符两态等价。
#[test]
fn path_contains_boundary() {
    if cfg!(windows) {
        let foo = Path::new("C:/work/foo");
        assert!(path_contains(foo, Path::new("C:/work/foo")));
        assert!(path_contains(foo, Path::new("C:/work/foo/bar/a.md")));
        assert!(path_contains(
            Path::new("C:\\work\\foo"),
            Path::new("c:/WORK/foo/bar/a.md")
        ));
        assert!(!path_contains(foo, Path::new("C:/work/foo2/a.md")));
        assert!(!path_contains(foo, Path::new("C:/work/fo")));
    } else {
        let foo = Path::new("/work/foo");
        assert!(path_contains(foo, Path::new("/work/foo/bar/a.md")));
        assert!(!path_contains(foo, Path::new("/work/foo2/a.md")));
    }
}

/// 回归锁：target 含多字节字符且字节总长超过 root 时，
/// 旧实现 `t[..r.len()]` 字节切片会切在多字节字符中间 → str 切片 panic
/// （`fs.open` 带模型输出的 CJK 绝对路径即可触发，WS handler 任务崩）。
/// 修复 = `str::get(..r.len())` 边界安全切片，非边界诚实返回 false。
#[test]
fn path_contains_multibyte_target_no_panic() {
    if cfg!(windows) {
        // root 5 字节；target "C:/中" 6 字节（C/: 3 + 中 3）——t[..5]
        // 落在中文字符第二字节 → 修复前 panic，修复后 false。
        let root = Path::new("C:/ws");
        assert!(!path_contains(root, Path::new("C:/中")));
        // 边界对齐形态（root_len 恰是 target 字符起点）：前缀不等 → false，
        // 不 panic（修复前后都应 false，钉住判定语义本身）。
        assert!(!path_contains(root, Path::new("C:/ab中")));
        // 前缀相等且后续多字节：正常 containment 命中。
        assert!(path_contains(
            Path::new("C:/ws"),
            Path::new("C:/ws/中文/文档.md")
        ));
        // root 自身含多字节（用户名形态）+ target 前缀不等：同样不 panic。
        let root_cn = Path::new("C:/usrs/张三");
        assert!(!path_contains(root_cn, Path::new("C:/usrs/李四/文件.md")));
    } else {
        // Unix 臂 starts_with 天然边界安全：语义同验。
        let root = Path::new("/ws");
        assert!(!path_contains(root, Path::new("/ws2/中")));
        assert!(path_contains(root, Path::new("/ws/中文.md")));
    }
}

fn resolve(ws: &TempDir, raw: &str) -> Result<ResolvedTarget, String> {
    resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        raw,
    )
}

/// gate 消费型拒绝断言测试的串行锁：resolve_click_target 每请求读
/// EDITOR_ACCESS 进程级槽（BUG 修复：链接围栏接 editor 开关），editor
/// 模块测试并发装槽置 full_access=true 会让这里的越界拒绝断言翻转。
/// 同持 [`crate::handlers::editor::EDITOR_TEST_LOCK`] 互斥——fs 侧永远
/// 看到未装配形态（None = 无闸 = 越界照拒）。security 裁剪形态无槽无锁
/// （返回占位 guard，调用点形态统一且不触发 let_unit_value lint）。
/// guard 有意横跨测试体内的 `.await`（串行化必须盖住 handle_cmd 调用点
/// 才能挡住并发装槽）——相关测试 fn 逐个挂 `allow(clippy::await_holding_lock)`
/// （nemesis-agent credential_domain_tests 同款先例）。
#[cfg(feature = "security")]
fn editor_slot_lock() -> parking_lot::MutexGuard<'static, ()> {
    crate::handlers::editor::EDITOR_TEST_LOCK.lock()
}

#[cfg(not(feature = "security"))]
fn editor_slot_lock() -> EditorSlotNoopGuard {
    EditorSlotNoopGuard
}

#[cfg(not(feature = "security"))]
struct EditorSlotNoopGuard;

/// 相对路径（含裸文件名）：拼 workspace root → 存在判定 + 类型。
/// Windows 臂同时钉分隔符统一（解析产物不得保留 join 的 `/` 混合形态）。
#[test]
fn open_resolve_relative_hits_workspace_file_and_dir() {
    let ws = setup_workspace();
    let t = resolve(&ws, "alpha.txt").unwrap();
    assert!(!t.is_dir);
    assert!(t.exists);
    assert_eq!(t.path, ws.path().join("alpha.txt"));

    std::fs::create_dir_all(ws.path().join("reports")).unwrap();
    let t = resolve(&ws, "reports").unwrap();
    assert!(t.is_dir);
    assert!(t.exists);
    assert_eq!(t.path, ws.path().join("reports"));

    let t = resolve(&ws, "src/main.rs").unwrap();
    assert_eq!(t.path, ws.path().join("src").join("main.rs"));

    // 反斜杠形态等价。
    let t = resolve(&ws, "src\\main.rs").unwrap();
    assert_eq!(t.path, ws.path().join("src").join("main.rs"));
    // 分隔符统一（2026-11-14 根修）：混合分隔符让 explorer /select 不稳，
    // 解析产物在 Windows 上必须是纯 `\`。
    if cfg!(windows) {
        assert!(
            !t.path.to_string_lossy().contains('/'),
            "解析产物仍有 `/`: {}",
            t.path.display()
        );
    }
}

/// `..` 段 / 空路径 → 诚实报错；**目录段点名且存在**的不存在文件 →
/// 祖先回退（返回最近存在祖先目录 exists=false，前端 toast 注记「文件
/// 未找到」）；**裸文件名/锚下无目录存在**（LLM 列界外目录的裸名形态，
/// 2026-11-14 BUG）→ 诚实报错 + 绝对路径指引——不再回退开锚根（与文件
/// 真实位置无关的目录，误导）。
#[test]
fn open_resolve_rejects_escape_and_missing() {
    let ws = setup_workspace();
    for bad in ["../outside", "src/../../x", ""] {
        let err = resolve(&ws, bad).unwrap_err();
        assert!(
            err.contains("越出 workspace") || err.contains("path 缺失"),
            "bad={bad:?} err={err}"
        );
    }
    // 裸文件名（无目录段）→ 报错 + 指引（不回退开 ws 根）。
    let err = resolve(&ws, "no_such.md").unwrap_err();
    assert!(err.contains("文件不存在"), "{err}");
    assert!(err.contains("绝对路径"), "应带绝对路径指引: {err}");
}

/// 祖先回退剥到最近**存在的**目录层（不是一律回根）：`src/no_such.md`
/// → src（存在）；`missing_dir/deeper/x.md` → 锚下无目录存在 → 报错 +
/// 指引（2026-11-14 BUG：编造前缀与裸名同误导类，不回退开锚根）。
#[test]
fn open_resolve_ancestor_is_deepest_existing_dir() {
    let ws = setup_workspace();
    let t = resolve(&ws, "src/no_such.md").unwrap();
    assert!(!t.exists);
    assert!(t.is_dir);
    assert_eq!(t.path, ws.path().join("src"));

    let err = resolve(&ws, "missing_dir/deeper/x.md").unwrap_err();
    assert!(err.contains("文件不存在"), "{err}");
    assert!(err.contains("绝对路径"), "应带绝对路径指引: {err}");
}

/// 绝对路径：workspace 内放行；集合外（系统目录）拒绝；集合内缺失 →
/// 祖先回退（绝不越界）。
#[test]
fn open_resolve_absolute_containment() {
    let _editor_slot = editor_slot_lock();
    let ws = setup_workspace();
    let inside = ws.path().join("alpha.txt");
    let t = resolve(&ws, &inside.to_string_lossy()).unwrap();
    assert!(!t.is_dir);
    assert!(t.exists);
    assert_eq!(t.path, inside);

    let sys_dir = if cfg!(windows) { "C:/Windows" } else { "/etc" };
    let err = resolve(&ws, sys_dir).unwrap_err();
    assert!(err.contains("越出 workspace"), "sys={sys_dir} err={err}");

    // 集合内绝对缺失 → 祖先回退到 ws 根。
    let missing_abs = ws.path().join("no_such.md");
    let t = resolve(&ws, &missing_abs.to_string_lossy()).unwrap();
    assert!(!t.exists);
    assert_eq!(t.path, ws.path());
}

/// main_workspace 与 session_root 分工（T4 形态，2026-11-14 用户实测
/// 失败场景回归锁）：session_root 指向项目目录时，相对路径先拼项目
/// 目录；**项目根未命中再试主 workspace**（锚链第二根）——项目会话里
/// 点主 workspace 文件此前必败，现在命中。
#[test]
fn open_resolve_session_root_vs_main_workspace() {
    let ws = setup_workspace();
    let proj = TempDir::new().unwrap();
    std::fs::write(proj.path().join("note.md"), "n").unwrap();

    // 相对路径拼项目目录（项目文件命中）。
    let t = resolve_click_target(
        proj.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "note.md",
    )
    .unwrap();
    assert_eq!(t.path, proj.path().join("note.md"));
    assert!(t.exists);

    // 锚链跨根：项目根没有的文件回落主 workspace 命中（B1 根修回归锁）。
    let t = resolve_click_target(
        proj.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "beta.rs",
    )
    .unwrap();
    assert!(t.exists);
    assert_eq!(t.path, ws.path().join("beta.rs"));

    // 锚链顺序：两根都有同名文件 → session root（项目目录）优先。
    std::fs::write(proj.path().join("alpha.txt"), "proj-copy").unwrap();
    let t = resolve_click_target(
        proj.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "alpha.txt",
    )
    .unwrap();
    assert_eq!(t.path, proj.path().join("alpha.txt"));

    // 主 workspace 内的文件经绝对路径仍可开（containment 集合含主 ws）。
    let inside_main = ws.path().join("alpha.txt");
    let t = resolve_click_target(
        proj.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        &inside_main.to_string_lossy(),
    )
    .unwrap();
    assert_eq!(t.path, inside_main);
}

/// 锚链允许根的 bridge 集成（T3 形态，2026-11-14 用户实测失败场景回归
/// 锁）：主会话（session root == 主 workspace）点**已注册项目目录**内的
/// 相对路径文件——此前单根必败，现在锚链第二根命中。
#[test]
fn open_resolve_anchor_chain_reaches_registered_project() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let ws = setup_workspace();
    let proj = TempDir::new().unwrap();
    std::fs::write(proj.path().join("note.md"), "n").unwrap();

    struct ProbeBridge(PathBuf);
    impl ProjectsBridge for ProbeBridge {
        fn list(&self) -> Vec<ProjectInfo> {
            vec![ProjectInfo {
                id: "p1".to_string(),
                name: "proj".to_string(),
                path: self.0.to_string_lossy().to_string(),
                created_at: "t".to_string(),
                running: false,
                instructions_trusted: true,
                extra_dirs: Vec::new(),
            }]
        }
        fn create(&self, _n: &str, _p: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn remove(&self, _id: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn rename(&self, _id: &str, _n: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn set_trust(&self, _id: &str, _t: bool) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn add_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn remove_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn owner_of(&self, _s: &str) -> Option<String> {
            None
        }
        fn loop_for_session(&self, _id: &str) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
            None
        }
        fn project_path(&self, _id: &str) -> Option<PathBuf> {
            None
        }
        fn bind_session(&self, _s: &str, _id: &str) -> Result<(), String> {
            Err("noop".to_string())
        }
        fn forget_session(&self, _s: &str) {}
    }
    set_projects_bridge_for_test(Some(Arc::new(ProbeBridge(proj.path().to_path_buf()))));
    let result = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "note.md",
    );
    // 断言前先摘 bridge（进程级共享槽——即使 assert 失败也不污染兄弟测试）。
    set_projects_bridge_for_test(None);
    let t = result.unwrap();
    assert!(t.exists);
    assert!(!t.is_dir);
    assert_eq!(t.path, proj.path().join("note.md"));
}

/// 项目目录名前缀剥段臂（workspace 视角路径回归锁，2026-11-14 冒烟实测
/// 暴露）：`myproj/note.md`（首段=注册项目目录叶名）——常规锚链 join 项目
/// 根会得 myproj\myproj\note.md 死路；剥首段后命中。覆盖四形态：带后续段
/// 命中 / 裸项目名=项目目录本身 / 后续段不存在时祖先落到项目根（不是
/// workspace）/ workspace 内字面同形路径优先于重解释。
#[test]
fn open_resolve_project_leaf_prefix_strip() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let ws = setup_workspace();
    let holder = TempDir::new().unwrap();
    let proj_root = holder.path().join("myproj");
    std::fs::create_dir_all(&proj_root).unwrap();
    std::fs::write(proj_root.join("note.md"), "n").unwrap();

    struct LeafBridge(PathBuf);
    impl ProjectsBridge for LeafBridge {
        fn list(&self) -> Vec<ProjectInfo> {
            vec![ProjectInfo {
                id: "p1".to_string(),
                name: "测试项目".to_string(),
                path: self.0.to_string_lossy().to_string(),
                created_at: "t".to_string(),
                running: false,
                instructions_trusted: true,
                extra_dirs: Vec::new(),
            }]
        }
        fn create(&self, _n: &str, _p: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn remove(&self, _id: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn rename(&self, _id: &str, _n: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn set_trust(&self, _id: &str, _t: bool) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn add_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn remove_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn owner_of(&self, _s: &str) -> Option<String> {
            None
        }
        fn loop_for_session(&self, _id: &str) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
            None
        }
        fn project_path(&self, _id: &str) -> Option<PathBuf> {
            None
        }
        fn bind_session(&self, _s: &str, _id: &str) -> Result<(), String> {
            Err("noop".to_string())
        }
        fn forget_session(&self, _s: &str) {}
    }
    set_projects_bridge_for_test(Some(Arc::new(LeafBridge(proj_root.clone()))));

    // 形态 1：首段=项目目录名 + 后续段 → 剥段命中项目内文件。
    let hit = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "myproj/note.md",
    );
    // 形态 2：裸项目名（无后续段）→ 项目目录本身。
    let bare = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "myproj",
    );
    // 形态 3：首段命中但后续段不存在 → 祖先回退落到项目根（比 workspace
    // 根更贴近用户意图）。
    let ghost = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "myproj/ghost.md",
    );
    // 形态 4：workspace 内真实存在同形字面路径（workspace\myproj\note.md）
    // → 字面优先于项目名重解释（常规锚链排在剥段臂之前）。
    std::fs::create_dir_all(ws.path().join("myproj")).unwrap();
    std::fs::write(ws.path().join("myproj").join("note.md"), "literal").unwrap();
    let literal = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        "myproj/note.md",
    );

    set_projects_bridge_for_test(None);

    let t = hit.unwrap();
    assert!(t.exists, "形态1 应命中项目内文件");
    assert!(!t.is_dir);
    assert_eq!(t.path, proj_root.join("note.md"));

    let t = bare.unwrap();
    assert!(t.exists && t.is_dir, "形态2 裸项目名应得项目目录本身");
    assert_eq!(t.path, proj_root);

    let t = ghost.unwrap();
    assert!(!t.exists && t.is_dir, "形态3 幽灵文件应回退祖先目录");
    assert_eq!(t.path, proj_root, "祖先应落到项目根而非 workspace 根");

    let t = literal.unwrap();
    assert!(t.exists, "形态4 字面路径应命中");
    assert_eq!(
        t.path,
        ws.path().join("myproj").join("note.md"),
        "workspace 字面同形路径优先于项目名重解释"
    );
}

/// 项目附加放行目录（extra_dirs）进人面打开白名单（2026-11-25 回归锁）：
/// 此前 `allowed_open_roots` 只认主根，extra_dir 内绝对路径点击必拒
///（语义倒挂——agent 围栏写面放行、人面打开反拒）。钉三臂：extra_dir
/// 目录本身命中 / extra_dir 内文件命中 / 白名单外系统目录照拒（extra_dirs
/// 放宽不波及任意路径——防诱导打开系统文件的闸不松）。
#[test]
fn open_resolve_project_extra_dirs_allowed() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let _editor_slot = editor_slot_lock();
    let ws = setup_workspace();
    let holder = TempDir::new().unwrap();
    let extra = holder.path().join("zoo-extra");
    std::fs::create_dir_all(&extra).unwrap();
    std::fs::write(extra.join("report.md"), "r").unwrap();

    struct ExtraBridge(PathBuf, Vec<String>);
    impl ProjectsBridge for ExtraBridge {
        fn list(&self) -> Vec<ProjectInfo> {
            vec![ProjectInfo {
                id: "p1".to_string(),
                name: "proj".to_string(),
                path: self.0.to_string_lossy().to_string(),
                created_at: "t".to_string(),
                running: false,
                instructions_trusted: true,
                extra_dirs: self.1.clone(),
            }]
        }
        fn create(&self, _n: &str, _p: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn remove(&self, _id: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn rename(&self, _id: &str, _n: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn set_trust(&self, _id: &str, _t: bool) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn add_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn remove_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
            Err("noop".to_string())
        }
        fn owner_of(&self, _s: &str) -> Option<String> {
            None
        }
        fn loop_for_session(&self, _id: &str) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
            None
        }
        fn project_path(&self, _id: &str) -> Option<PathBuf> {
            None
        }
        fn bind_session(&self, _s: &str, _id: &str) -> Result<(), String> {
            Err("noop".to_string())
        }
        fn forget_session(&self, _s: &str) {}
    }
    set_projects_bridge_for_test(Some(Arc::new(ExtraBridge(
        holder.path().join("proj-main"),
        vec![extra.to_string_lossy().to_string()],
    ))));

    // 绝对路径在 extra_dir 内：目录本身 / 目录内文件。
    let dir = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        &extra.to_string_lossy(),
    );
    let file = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        &extra.join("report.md").to_string_lossy(),
    );
    // 白名单外系统目录照拒。
    let sys_dir = if cfg!(windows) { "C:/Windows" } else { "/etc" };
    let oob = resolve_click_target(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        sys_dir,
    );

    // 断言前先摘 bridge（进程级共享槽——即使 assert 失败也不污染兄弟测试）。
    set_projects_bridge_for_test(None);

    let t = dir.unwrap();
    assert!(t.exists && t.is_dir, "extra_dir 目录本身应命中");
    assert_eq!(t.path, extra);
    let t = file.unwrap();
    assert!(t.exists && !t.is_dir, "extra_dir 内文件应命中");
    assert_eq!(t.path, extra.join("report.md"));
    let err = oob.unwrap_err();
    assert!(err.contains("越出 workspace"), "{err}");
}

/// handle_cmd 层错误路径（不触发 spawn）：缺 path / 越界。
#[tokio::test]
// editor 槽测试互斥锁刻意横跨整个测试体（跨测试串行化；current-thread
// runtime 内无并发争用者）——await_holding_lock 定点豁免。
#[allow(clippy::await_holding_lock)]
async fn open_handle_cmd_error_paths() {
    let _editor_slot = editor_slot_lock();
    let ws = setup_workspace();
    let h = FsHandler::new();
    let ctx = ctx_with_workspace(&ws);

    let err = h
        .handle_cmd("open", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("path 缺失"), "{err}");

    let sys_dir = if cfg!(windows) { "C:/Windows" } else { "/etc" };
    let err = h
        .handle_cmd("open", Some(serde_json::json!({ "path": sys_dir })), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("越出 workspace"), "{err}");
}

// fs.reveal：右键「打开所在目录」（错误面不 spawn；成功臂调系统文件
// 管理器，不进单测——open 同纪律。解析/containment/祖先回退语义与 open
// 全同源，已由 resolve_click_target 测试组覆盖，此处只钉 handle_cmd
// 错误路径 + 命令清单在册。**祖先回退后 reveal 对缺失文件不再报错**
// （开最近存在祖先目录 = spawn 臂，结构性豁免不进单测）。

#[tokio::test]
// editor 槽测试互斥锁刻意横跨整个测试体（同 open_handle_cmd_error_paths 豁免注记）。
#[allow(clippy::await_holding_lock)]
async fn reveal_handle_cmd_error_paths() {
    let _editor_slot = editor_slot_lock();
    let ws = setup_workspace();
    let h = FsHandler::new();
    let ctx = ctx_with_workspace(&ws);

    let err = h
        .handle_cmd("reveal", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("path 缺失"), "{err}");

    let sys_dir = if cfg!(windows) { "C:/Windows" } else { "/etc" };
    let err = h
        .handle_cmd("reveal", Some(serde_json::json!({ "path": sys_dir })), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("越出 workspace"), "{err}");
}

#[test]
fn module_commands_include_reveal_and_resolve() {
    let cmds = FsHandler::new().commands();
    assert!(cmds.contains(&"reveal"));
    assert!(cmds.contains(&"resolve"));
}

// fs.resolve：纯决策面契约（不 spawn——复制路径等只需要「绝对路径 +
// 存在性」；同一解析阶梯，open/reveal 全同源）。

#[tokio::test]
// editor 槽测试互斥锁刻意横跨整个测试体（同 open_handle_cmd_error_paths 豁免注记）。
#[allow(clippy::await_holding_lock)]
async fn resolve_handle_cmd_contract() {
    let _editor_slot = editor_slot_lock();
    let ws = setup_workspace();
    let h = FsHandler::new();
    let ctx = ctx_with_workspace(&ws);

    // 存在文件：绝对路径 + 类型 + 存在性。
    let out = h
        .handle_cmd(
            "resolve",
            Some(serde_json::json!({ "path": "alpha.txt" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        out["path"],
        ws.path().join("alpha.txt").to_string_lossy().to_string()
    );
    assert_eq!(out["kind"], "file");
    assert_eq!(out["exists"], true);

    // 缺失文件 · 裸名（无目录段）：2026-11-14 BUG 新语义 = 诚实报错 +
    // 指引（不回退开锚根——目录信息从源头就缺失，开锚根是误导）。
    let err = h
        .handle_cmd(
            "resolve",
            Some(serde_json::json!({ "path": "no_such.md" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("文件不存在"), "{err}");
    assert!(err.contains("绝对路径"), "应带绝对路径指引: {err}");

    // 越界照常诚实报错（不回退不 spawn）。
    let sys_dir = if cfg!(windows) { "C:/Windows" } else { "/etc" };
    let err = h
        .handle_cmd(
            "resolve",
            Some(serde_json::json!({ "path": sys_dir })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("越出 workspace"), "{err}");
}

// 存在性回退（用户设计：CJK 引导语粘连剥前缀找真实文件）----

/// 相对路径头粘连：「见docs/总结.md」→ 剥引导语 → docs/总结.md 命中。
#[test]
fn open_resolve_fallback_strips_cjk_prefix_relative() {
    let ws = setup_workspace();
    std::fs::create_dir_all(ws.path().join("docs")).unwrap();
    std::fs::write(ws.path().join("docs/总结.md"), "# s").unwrap();

    let t = resolve(&ws, "见docs/总结.md").unwrap();
    assert!(!t.is_dir);
    assert!(t.exists);
    assert_eq!(t.path, ws.path().join("docs").join("总结.md"));
}

/// 绝对路径头粘连：「文件在<abs>」→ 剥引导语 → 绝对路径命中（containment 照过）。
#[test]
fn open_resolve_fallback_strips_cjk_prefix_absolute() {
    let ws = setup_workspace();
    let abs = ws.path().join("alpha.txt");
    let raw = format!("文件在{}", abs.to_string_lossy());

    let t = resolve(&ws, &raw).unwrap();
    assert!(!t.is_dir);
    assert!(t.exists);
    assert_eq!(t.path, abs);
}

/// 回退候选不放松任何闸：候选含 `..` 段被 normalize 闸拒绝（不进解析
/// 链），工作区外的真实文件即使存在也**绝不被打开**（2026-11-14 BUG
/// 新语义：候选闸拒绝后全链无命中 → 诚实报错，连祖先回退都不落——
/// 安全面收紧：旧行为落 inner 根，现在直接报错）。
#[test]
fn open_resolve_fallback_skips_dotdot_candidates() {
    let outer = TempDir::new().unwrap();
    let inner = outer.path().join("ws");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(outer.path().join("sibling.md"), "outside").unwrap();

    let err = resolve_click_target(
        inner.to_str().unwrap(),
        inner.to_str().unwrap(),
        "见../sibling.md",
    )
    .unwrap_err();
    // 候选「../sibling.md」被.. 闸跳过 → 无命中 → 诚实报错（若候选闸
    // 失效，这里会打开 outer/sibling.md = 逃逸；报错形态下不可能逃逸）。
    assert!(err.contains("文件不存在"), "{err}");
    assert!(err.contains("绝对路径"), "应带绝对路径指引: {err}");
}

/// 纯 ASCII 不存在路径（裸名形态）：无 CJK 候选 → 直接落「全链无命中」
/// 报错 + 指引（2026-11-14 BUG 新语义——裸名不回退开锚根）。
#[test]
fn open_resolve_ascii_missing_falls_back_to_ancestor() {
    let ws = setup_workspace();
    let err = resolve(&ws, "no_such.md").unwrap_err();
    assert!(err.contains("文件不存在"), "{err}");
    assert!(err.contains("绝对路径"), "应带绝对路径指引: {err}");
}

/// 候选生成纯函数：边界扫描口径（CJK→ASCII 词字符/分隔符才切；
/// 全角标点不切；同候选去重）。
#[test]
fn cjk_boundary_candidates_scan() {
    // 引导语粘连：单边界 → 单候选。
    assert_eq!(cjk_boundary_candidates("见docs/总结.md"), ["docs/总结.md"]);
    // 绝对路径盘符边界。
    assert_eq!(cjk_boundary_candidates("文件在C:/ws/a.md"), ["C:/ws/a.md"]);
    // 无边界 → 空。
    assert!(cjk_boundary_candidates("plain/path.md").is_empty());
    // 全角冒号后不切。
    assert!(cjk_boundary_candidates("路径：docs/a.md").is_empty());
    // CJK 文件名后跟扩展名点：切出的 ".md" 碎片被过滤，不产生垃圾候选。
    assert_eq!(cjk_boundary_candidates("见docs/总结.md"), ["docs/总结.md"]);
    assert!(cjk_boundary_candidates("报告总结.md").is_empty());
}

// ===== editor 开关闸接线（2026-11-14 BUG：链接围栏未接 editor 开关）====

/// 闭包 gate 构造（测试注入 try_resolve_chain，不碰进程级 EDITOR_ACCESS
/// 槽——判别语义由真 EditorAccessState 的同源测试另钉）。
fn static_gate(allowed: bool) -> Option<EditorFenceGate> {
    Some(Arc::new(move |_p: &str, _wd: bool| allowed))
}

/// 界外输入形态（平台各自有真绝对路径——Unix 上 "C:/x" 是相对形态，
/// 进不了绝对臂）。
fn sys_path() -> &'static str {
    if cfg!(windows) {
        "C:/Windows/notepad.exe"
    } else {
        "/etc/hostname"
    }
}

/// 无闸（未装配形态）：越界照拒（fail-safe），security feature 下拒绝
/// 文案带解除指引（裁剪形态无开关，指引一并缺席）。
#[test]
fn editor_gate_absent_out_of_bounds_denies_with_hint() {
    let ws = setup_workspace();
    let outcome = try_resolve_chain(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        sys_path(),
        None,
    );
    match outcome {
        ChainOutcome::OutOfBounds(e) => {
            assert!(e.contains("越出 workspace"), "{e}");
            if cfg!(feature = "security") {
                assert!(e.contains("Full Access"), "拒绝文案应带解除指引: {e}");
            }
        }
        other => panic!("期望 OutOfBounds，得 {other:?}"),
    }
}

/// gate 关（Full Access 关的装配态）：判定与无闸一致——越界照拒。
#[test]
fn editor_gate_closed_out_of_bounds_denies() {
    let ws = setup_workspace();
    let outcome = try_resolve_chain(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        sys_path(),
        static_gate(false).as_ref(),
    );
    assert!(
        matches!(outcome, ChainOutcome::OutOfBounds(_)),
        "{outcome:?}"
    );
}

/// gate 开（Full Access 开）+ 界外存在文件 → Hit：放行走同一存在性判定，
/// 不新增探测面语义。
#[test]
fn editor_gate_open_out_of_bounds_existing_hits() {
    let ws = setup_workspace();
    let outer = TempDir::new().unwrap();
    let f = outer.path().join("outside.md");
    std::fs::write(&f, "o").unwrap();
    let outcome = try_resolve_chain(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        &f.to_string_lossy(),
        static_gate(true).as_ref(),
    );
    match outcome {
        ChainOutcome::Hit(t) => {
            assert!(t.exists && !t.is_dir);
            assert_eq!(t.path, f);
        }
        other => panic!("期望 Hit，得 {other:?}"),
    }
}

/// gate 开 + 界外不存在 → 祖先回退**无界**（放行语义是整条路径，祖先
/// 剥段不再折返 containment）：剥到第一个存在目录即胜（outer 根）。
#[test]
fn editor_gate_open_missing_out_of_bounds_ancestor_unbounded() {
    let ws = setup_workspace();
    let outer = TempDir::new().unwrap();
    let ghost = outer.path().join("no_such.md");
    let outcome = try_resolve_chain(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        &ghost.to_string_lossy(),
        static_gate(true).as_ref(),
    );
    match outcome {
        ChainOutcome::Miss(Some(a), e) => {
            assert!(!a.exists && a.is_dir);
            assert_eq!(a.path, outer.path(), "祖先应落在界外最近存在目录");
            assert!(e.contains("文件不存在"), "{e}");
        }
        other => panic!("期望 Miss(Some)，得 {other:?}"),
    }
}

/// 界内路径行为零变化：gate 开/关都不经界内臂（containment 先行放行）。
#[test]
fn editor_gate_inside_paths_unchanged() {
    let ws = setup_workspace();
    let inside = ws.path().join("alpha.txt");
    for gate in [static_gate(true), static_gate(false)] {
        let outcome = try_resolve_chain(
            ws.path().to_str().unwrap(),
            ws.path().to_str().unwrap(),
            &inside.to_string_lossy(),
            gate.as_ref(),
        );
        match outcome {
            ChainOutcome::Hit(t) => {
                assert!(t.exists);
                assert_eq!(t.path, inside);
            }
            other => panic!("界内路径应无条件命中，得 {other:?}"),
        }
    }
}

/// 真 EditorAccessState 同源测试：fence_gate 读族判别（full 开 → 界外
/// 放行；关 → 界外拒）与 agent 工具围栏同一实例同判——链接围栏接的
/// 就是这份闸（BUG 修复验收口径）。
#[cfg(feature = "security")]
#[test]
fn editor_gate_real_state_same_source_semantics() {
    use nemesis_security::editor_access::EditorAccessState;
    let ws = setup_workspace();
    let outer = TempDir::new().unwrap();
    let f = outer.path().join("outside.md");
    std::fs::write(&f, "o").unwrap();

    // 关态：拒。
    let state = EditorAccessState::new();
    state.set_flags(false, false);
    let gate = state.fence_gate();
    let outcome = try_resolve_chain(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        &f.to_string_lossy(),
        Some(&gate),
    );
    assert!(
        matches!(outcome, ChainOutcome::OutOfBounds(_)),
        "关态应拒界外: {outcome:?}"
    );

    // 开态（full on）：放行命中（同一实例翻开关即生效——闸每请求现取）。
    state.set_flags(true, false);
    let gate = state.fence_gate();
    let outcome = try_resolve_chain(
        ws.path().to_str().unwrap(),
        ws.path().to_str().unwrap(),
        &f.to_string_lossy(),
        Some(&gate),
    );
    match outcome {
        ChainOutcome::Hit(t) => {
            assert!(t.exists);
            assert_eq!(t.path, f);
        }
        other => panic!("开态应放行界外存在文件，得 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// BUG-20261204-028 回归锁：链接条目（symlink/junction）不得成为界外枚举面
// ---------------------------------------------------------------------------

/// 链接创建免提权降级链：symlink_dir（开发者模式/管理员）→ junction
/// （mklink /J，任何用户）。与 loop_tools/tests.rs make_dir_link 同形。
#[cfg(windows)]
fn make_dir_link(target: &Path, link: &Path) {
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
        "创建目录链接失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn make_dir_link(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// @ 补全的遍历对目录链接不跟随：界外目录条目名不得经链接目录列出。
/// 旧 path.is_dir() 跟随 → 链接目录入队递归 → 界外文件名进补全结果。
#[test]
fn complete_path_skips_link_dir_recursion() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "s").unwrap();
    std::fs::write(ws.join("local.txt"), "l").unwrap();

    make_dir_link(&outside, &ws.join("linked"));

    let h = FsHandler::new();
    let v = h
        .complete_path_in(ws.to_str().unwrap(), "l")
        .expect("complete_path must succeed");
    let paths: Vec<String> = v["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect();
    assert!(
        !paths.iter().any(|p| p.contains("secret")),
        "界外条目名不得经链接目录进补全: {paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.starts_with("linked")),
        "链接入口名本身可见: {paths:?}"
    );
}

/// fs.tree 入口是链接目录时诚实拒绝（read_dir 会直接列出界外目标条目，
/// list_level 的 file_type 判定只防递归深入防不了入口）。
#[test]
fn tree_rejects_link_dir_entry() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "s").unwrap();

    make_dir_link(&outside, &ws.join("linked"));

    let h = FsHandler::new();
    let err = h.tree_in(ws.to_str().unwrap(), "linked", 2).unwrap_err();
    assert!(err.contains("符号链接"), "链接目录入口必须诚实拒绝: {err}");
    // ws 层列出时链接条目照常可见（列名合法，只是不透读不跟入）。
    let v = tree(&tmp, "ws", 1);
    let names: Vec<&str> = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"linked"), "{v}");
    assert!(
        !v["entries"].to_string().contains("secret"),
        "界外条目名不得出现在根层树里: {v}"
    );
}
