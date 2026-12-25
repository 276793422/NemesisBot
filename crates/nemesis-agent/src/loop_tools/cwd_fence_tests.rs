//! exec 族 cwd 围栏统一升格测试（2026-12-23 统一围栏：WorkspaceBoundary 升格）。
//!
//! 修复前缺陷：项目会话扩展目录（extra_dirs）只放行文件工具
//! （`validate_workspace_path` 认 `extra_roots`），exec 族 cwd 落点围栏是
//! 另一套单根比对——扩展目录里 list_dir 可读、exec / run_script /
//! run_checks / background_start / delegate_start / git 全拒（用户实测：
//! 附加目录里 git 命令无法执行）。
//!
//! 修复形态（栅栏函数统一）：
//! - `WorkspaceBoundary::allows_cwd` = cwd 放行域判定**单一真相源**
//!   （主根 ∪ `extra_roots`）；
//! - `resolve_cwd`（exec/run_script/run_checks/background_start/
//!   delegate_start/git 共用判定点）boundary 在场时问 `allows_cwd`；
//! - run_checks 新增 `cwd` 参数、git 新增 `repo_root` 参数——校验过的
//!   就是打开的；
//! - registry / delegate 装配点链式注入同一 boundary。
//!
//! 本文件四块：allows_cwd 判定矩阵 / resolve_cwd 多根矩阵 / 六工具行为化
//! 端到端（扩展目录内执行成功 + 界外拒绝 + 进程零启动）/ registry 自检
//! （凡带目录参数的注册工具必过围栏——「每扇门前面都有栅栏」的表面锁）。

use super::{
    ExecTool, GitTool, RunChecksTool, RunScriptTool, SharedToolConfig, Tool, WorkspaceBoundary,
};
use crate::background_registry::{BackgroundProcessRegistry, BackgroundStartTool, resolve_cwd};
use crate::context::RequestContext;
use crate::delegate_registry::{DelegateManager, DelegateStartTool};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat1", "user1", "sess1")
}

fn temp_dir(tag: &str) -> PathBuf {
    // 唯一性用进程内原子计数器：line!() 在帮助函数体内展开恒为同一行，
    // 各测试同名目录会在并行下互删（A 收尾 remove_dir_all 删掉 B 正用作
    // spawn cwd 的目录 → os error 267/183 假红）。
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "nemesis_cwd_fence_{}_{}_{}",
        tag,
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn boundary(root: &Path, extra_roots: Vec<PathBuf>) -> WorkspaceBoundary {
    WorkspaceBoundary {
        root: root.to_path_buf(),
        restrict: true,
        extra_roots,
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    }
}

fn gate_allow() -> super::EditorGate {
    Arc::new(|_p: &str, _w: bool| true)
}

/// init 一个裸 temp 仓（git 缺席返回 false，沿用 git_tool_tests 约定）。
fn init_repo(dir: &Path) -> bool {
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// allows_cwd：cwd 放行域判定矩阵（单一真相源本尊）
// ---------------------------------------------------------------------------

#[test]
fn allows_cwd_domain_matrix() {
    let ws = temp_dir("ws");
    let extra = temp_dir("extra");
    let read_extra = temp_dir("read_extra");
    let forbidden = temp_dir("forbidden");

    let mut b = boundary(&ws, vec![extra.clone()]);
    b.read_extra_roots = vec![read_extra.clone()];

    // 主根内（含不存在的深层子目录——最长存在祖先 + 尾部）。
    assert!(b.allows_cwd(&ws));
    assert!(b.allows_cwd(&ws.join("sub/dir/deep")));
    // 扩展根内（含深层）。
    assert!(b.allows_cwd(&extra));
    assert!(b.allows_cwd(&extra.join("a/b")));
    // 只读根**不**解锁 cwd（read_extra_roots 是读族专用语义）。
    assert!(!b.allows_cwd(&read_extra));
    // 域外恒 false。
    assert!(!b.allows_cwd(&forbidden));
    // `..` 逃逸到兄弟目录 → false。
    assert!(!b.allows_cwd(&extra.join("..").join("elsewhere")));

    // 空根守卫：extra_roots 里的空路径必须被跳过——空路径是任何路径的
    // 前缀，不跳过 = 整域放行。只放一个空根：任何界外路径都必须拒
    // （守卫缺席时 starts_with(空路径) 恒真，本断言即红）。
    let b_empty_root = boundary(&ws, vec![PathBuf::from("")]);
    assert!(!b_empty_root.allows_cwd(&forbidden));
    // 正常根与空根混排时正常根仍然生效。
    let b_mixed = boundary(&ws, vec![PathBuf::from(""), extra.clone()]);
    assert!(b_mixed.allows_cwd(&extra));

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&read_extra);
    let _ = std::fs::remove_dir_all(&forbidden);
}

// ---------------------------------------------------------------------------
// resolve_cwd：多根矩阵（boundary 在场 / 缺席 / 闸救界外 / protect 树不参与）
// ---------------------------------------------------------------------------

#[test]
fn resolve_cwd_multi_root_matrix() {
    let ws = temp_dir("ws");
    let extra = temp_dir("extra");
    let forbidden = temp_dir("forbidden");
    let ws_s = ws.to_string_lossy().to_string();
    let extra_s = extra.to_string_lossy().to_string();
    let forbidden_s = forbidden.to_string_lossy().to_string();
    let b = boundary(&ws, vec![extra.clone()]);

    // boundary 在场：扩展目录放行（本轮修复的核心断言）。
    let ok = resolve_cwd(&ws_s, true, Some(&extra_s), None, Some(&b)).unwrap();
    assert_eq!(ok, extra_s);
    // 界外仍拒（扩展目录 ≠ 全域放行）；文案与 exec 族同源（带解锁指引）。
    let err = resolve_cwd(&ws_s, true, Some(&forbidden_s), None, Some(&b)).unwrap_err();
    assert!(
        err.contains("outside workspace") && err.contains("Full Access"),
        "{err}"
    );
    // boundary 缺席 = 单根基线：扩展目录拒绝（旧行为字节不变）。
    assert!(resolve_cwd(&ws_s, true, Some(&extra_s), None, None).is_err());
    // 空 extra_roots 等价基线。
    assert!(
        resolve_cwd(
            &ws_s,
            true,
            Some(&extra_s),
            None,
            Some(&boundary(&ws, vec![]))
        )
        .is_err()
    );
    // cwd 缺省 = workspace（boundary 在场同样成立）。
    assert_eq!(
        resolve_cwd(&ws_s, true, None, None, Some(&b)).unwrap(),
        ws_s
    );
    // Full Access 闸仍可救界外（闸语义不变，多根形态下同样生效）。
    resolve_cwd(
        &ws_s,
        true,
        Some(&forbidden_s),
        Some(&gate_allow()),
        Some(&b),
    )
    .unwrap();

    // protect 树不参与 cwd 判定：workspace/logs 是文件围栏 protect 闸的
    // 语义，exec cwd 落 logs 恒放行（历史行为回归锁）。
    let mut b_logs = boundary(&ws, vec![]);
    b_logs.protect_log_tree = true;
    let logs = ws.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    resolve_cwd(
        &ws_s,
        true,
        Some(logs.to_string_lossy().as_ref()),
        None,
        Some(&b_logs),
    )
    .unwrap();

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&forbidden);
}

// ---------------------------------------------------------------------------
// 行为化端到端：扩展目录内执行成功 + 界外拒绝（进程零启动）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn exec_and_background_start_run_inside_extra_dir() {
    let ws = temp_dir("ws");
    let extra = temp_dir("extra");
    let forbidden = temp_dir("forbidden");
    let b = Arc::new(boundary(&ws, vec![extra.clone()]));

    // exec：扩展目录内执行成功（效果面断言——输出带 marker）。
    let exec = ExecTool::new(&ws.to_string_lossy(), true).with_boundary(b.clone());
    let out = exec
        .execute(
            &serde_json::json!({"command": "echo fence-extra-ok", "cwd": extra.to_string_lossy()})
                .to_string(),
            &ctx(),
        )
        .await
        .expect("扩展目录内 exec 必须放行（统一围栏核心修复）");
    assert!(out.contains("fence-extra-ok"), "{out}");
    // exec：界外拒绝，进程未启动。
    let err = exec
        .execute(
            &serde_json::json!({"command": "echo nope", "cwd": forbidden.to_string_lossy()})
                .to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("Access denied") && err.contains("outside workspace"),
        "{err}"
    );

    // background_start：扩展目录内起任务成功。
    let bg = BackgroundStartTool::new(
        &ws.to_string_lossy(),
        true,
        Arc::new(BackgroundProcessRegistry::new()),
    )
    .with_boundary(b.clone());
    let out = bg
        .execute(
            &serde_json::json!({"command": "echo bg-extra-ok", "cwd": extra.to_string_lossy()})
                .to_string(),
            &ctx(),
        )
        .await
        .expect("扩展目录内 background_start 必须放行");
    assert!(out.contains("job_id"), "{out}");
    // background_start：界外拒绝（resolve_cwd 先于 spawn）。
    let err = bg
        .execute(
            &serde_json::json!({"command": "echo nope", "cwd": forbidden.to_string_lossy()})
                .to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("Access denied") && err.contains("outside workspace"),
        "{err}"
    );

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&forbidden);
}

#[tokio::test]
async fn run_script_and_run_checks_cwd_fence() {
    let ws = temp_dir("ws");
    let extra = temp_dir("extra");
    let empty_extra = temp_dir("empty_extra");
    let forbidden = temp_dir("forbidden");
    let extra_s = extra.to_string_lossy().to_string();
    let empty_extra_s = empty_extra.to_string_lossy().to_string();
    let b = Arc::new(boundary(&ws, vec![extra.clone(), empty_extra.clone()]));

    // run_script：扩展目录内成功。
    let rs = RunScriptTool::new(&ws.to_string_lossy(), true).with_boundary(b.clone());
    let out = rs
        .execute(
            &serde_json::json!({
                "interpreter": "bash",
                "flag": "-c",
                "script": "echo rs-extra-ok",
                "cwd": extra_s,
            })
            .to_string(),
            &ctx(),
        )
        .await
        .expect("扩展目录内 run_script 必须放行");
    assert!(out.contains("rs-extra-ok"), "{out}");

    // run_checks：扩展目录内过围栏 + cwd 生效——无标记目录落
    // 「No recognizable project in '<cwd>'」（探测在该目录里做的），绝非
    // 围栏拒绝。这条同时锁住：围栏放行（fence 过了才到探测）+ 新 cwd
    // 参数真实生效（报错点名 cwd 目录）。
    let rc = RunChecksTool::new(&ws.to_string_lossy()).with_boundary(b.clone());
    let err = rc
        .execute(
            &serde_json::json!({"cwd": empty_extra_s}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("No recognizable project"), "{err}");
    assert!(
        err.contains(&empty_extra_s),
        "error must name the cwd: {err}"
    );
    assert!(!err.contains("Access denied"), "{err}");
    // run_checks：界外拒绝（围栏先于探测，进程零启动）。
    let err = rc
        .execute(
            &serde_json::json!({"cwd": forbidden.to_string_lossy()}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("Access denied"), "{err}");
    assert!(!err.contains("No recognizable project"), "{err}");

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&empty_extra);
    let _ = std::fs::remove_dir_all(&forbidden);
}

#[tokio::test]
async fn git_repo_root_fence() {
    let ws = temp_dir("ws");
    let extra = temp_dir("extra");
    let forbidden = temp_dir("forbidden");
    let extra_s = extra.to_string_lossy().to_string();
    if !init_repo(&extra) {
        return; // git 缺席诚实跳过（git_tool_tests 同约定）
    }
    let b = Arc::new(boundary(&ws, vec![extra.clone()]));
    let git = GitTool::new(ws.to_string_lossy().to_string()).with_boundary(b);

    // repo_root 落扩展目录：真实 git 在扩展目录里的仓库上执行成功。
    let out = git
        .execute(
            &serde_json::json!({"action": "status", "repo_root": extra_s}).to_string(),
            &ctx(),
        )
        .await
        .expect("扩展目录内 git repo_root 必须放行");
    assert!(!out.trim().is_empty(), "status must produce output: {out}");

    // repo_root 界外：围栏拒绝（git 零启动——forbidden 连仓库都不是，
    // 若错误来自 git 会是 not a git repository 而非围栏文案）。
    let err = git
        .execute(
            &serde_json::json!({"action": "status", "repo_root": forbidden.to_string_lossy()})
                .to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("Access denied")
            && err.contains("outside workspace")
            && err.contains("Full Access"),
        "{err}"
    );

    // 缺省（无 repo_root）= workspace：围栏恒过（workspace 即主根），
    // temp 目录不是仓库 → 错误来自 git 而非围栏（旧行为回归锁）。
    let err = git
        .execute(&serde_json::json!({"action": "status"}).to_string(), &ctx())
        .await
        .unwrap_err();
    assert!(!err.contains("Access denied"), "{err}");

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&forbidden);
}

#[tokio::test]
async fn delegate_start_cwd_fence() {
    let ws = temp_dir("ws");
    let extra = temp_dir("extra");
    let forbidden = temp_dir("forbidden");
    let extra_s = extra.to_string_lossy().to_string();
    let b = Arc::new(boundary(&ws, vec![extra.clone()]));

    // CLI 路径给一个必然不存在的假路径：围栏通过后失败发生在 spawn
    // （错误不再是围栏拒绝），围栏拒绝时进程零启动。delegate_start 与
    // exec 族同吃 resolve_cwd，错误顺序 = 先 CLI 检查后围栏。
    let mk = |boundary: Option<Arc<WorkspaceBoundary>>| {
        let t = DelegateStartTool::new(
            &ws.to_string_lossy(),
            true,
            600,
            Some("nemesis-cf-missing-claude".to_string()),
            None,
            String::new(),
            Arc::new(DelegateManager::new()),
        );
        match boundary {
            Some(x) => t.with_boundary(x),
            None => t,
        }
    };

    // 基线（无 boundary）：扩展目录拒绝（旧行为）。
    let err = mk(None)
        .execute(
            &serde_json::json!({"cli": "claude", "cwd": extra_s}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("outside workspace"), "{err}");

    // boundary 在场：扩展目录过围栏（错误来自后续 spawn 缺失 CLI）。
    let err = mk(Some(b.clone()))
        .execute(
            &serde_json::json!({"cli": "claude", "cwd": extra_s}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(
        !err.contains("outside workspace") && !err.contains("Access denied"),
        "fence must pass for extra dir (failure should be spawn, not denial): {err}"
    );

    // 界外仍拒（boundary 在场也一样）。
    let err = mk(Some(b))
        .execute(
            &serde_json::json!({"cli": "claude", "cwd": forbidden.to_string_lossy()}).to_string(),
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("outside workspace"), "{err}");

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&forbidden);
}

// ---------------------------------------------------------------------------
// registry 自检：凡带目录参数的注册工具必过围栏（表面锁）
// ---------------------------------------------------------------------------

/// registry 自检（「每个接口前面都应该有个栅栏函数」的注册表面回归锁）：
///
/// ① 花名册：遍历 `register_shared_tools` 全部工具，schema properties 里
///    凡目录参数（`cwd`/`working_dir`/`repo_root`）者必须**恰好**是本表
///    五处——新工具带目录参数进来 = 此处红，强制接 resolve_cwd +
///    registry with_boundary + 更新本表（漏接线在注册表面就被抓住）。
/// ② 行为化：五处目录参数落扩展目录不得报围栏拒绝（真实执行链）；落
///    界外必须围栏拒绝（进程零启动）。
#[tokio::test]
async fn registry_self_check_every_dir_param_is_fenced() {
    let ws = temp_dir("ws");
    let extra = temp_dir("extra");
    let forbidden = temp_dir("forbidden");
    if !init_repo(&extra) {
        return; // git 缺席诚实跳过（git_tool_tests 同约定）
    }
    let extra_s = extra.to_string_lossy().to_string();

    let cfg = SharedToolConfig {
        workspace: Some(ws.to_string_lossy().to_string()),
        workspace_boundary: Some(Arc::new(boundary(&ws, vec![extra.clone()]))),
        background_registry: Some(Arc::new(BackgroundProcessRegistry::new())),
        ..Default::default()
    };
    let tools = super::register_shared_tools(&cfg);

    // ① 花名册（按能力自动发现，不按名字硬编码遍历顺序）。
    let dir_param_of = |tool: &dyn Tool| -> Option<&'static str> {
        let params = tool.parameters();
        let props = params.get("properties")?.as_object()?;
        ["cwd", "working_dir", "repo_root"]
            .into_iter()
            .find(|&key| props.contains_key(key))
    };
    let mut discovered: Vec<(String, &'static str)> = tools
        .iter()
        .filter_map(|(name, tool)| dir_param_of(tool.as_ref()).map(|k| (name.clone(), k)))
        .collect();
    discovered.sort();
    assert_eq!(
        discovered,
        vec![
            ("background_start".to_string(), "cwd"),
            ("exec".to_string(), "cwd"),
            ("git".to_string(), "repo_root"),
            ("run_checks".to_string(), "cwd"),
            ("run_script".to_string(), "cwd"),
        ],
        "带目录参数的注册工具花名册漂移——新工具必须接 resolve_cwd + registry \
         with_boundary + 更新本测试（exec_async 封存不在注册表；delegate_start \
         在装配点单独接线，不走本表面）"
    );

    // ② 行为化：扩展目录放行（错误若发生也不得是围栏拒绝）+ 界外必拒。
    let args_for = |name: &str, key: &str, dir: &str| -> serde_json::Value {
        let mut v = match name {
            "exec" | "background_start" => serde_json::json!({"command": "echo fence-ok"}),
            "run_script" => serde_json::json!({
                "interpreter": "bash", "flag": "-c", "script": "echo fence-ok"
            }),
            "git" => serde_json::json!({"action": "status"}),
            // 其余形态（run_checks 等）：无必填参数，仅目录参数。
            _ => serde_json::json!({}),
        };
        v[key] = serde_json::json!(dir);
        v
    };
    for (name, key) in &discovered {
        let tool = tools.get(name).unwrap();
        // 扩展目录：围栏必须放行。
        match tool
            .execute(&args_for(name, key, &extra_s).to_string(), &ctx())
            .await
        {
            Ok(_) => {}
            Err(e) => assert!(
                !e.contains("Access denied") && !e.contains("outside workspace"),
                "{name}.{key}: 扩展目录不得被围栏拒绝: {e}"
            ),
        }
        // 界外：围栏必须拒绝（先于探测/执行——错误不得是工具自身的
        // 业务错误）。
        let e = tool
            .execute(
                &args_for(name, key, &forbidden.to_string_lossy()).to_string(),
                &ctx(),
            )
            .await
            .unwrap_err();
        assert!(
            e.contains("Access denied") && e.contains("outside workspace"),
            "{name}.{key}: 界外必须围栏拒绝（进程零启动）: {e}"
        );
    }

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&extra);
    let _ = std::fs::remove_dir_all(&forbidden);
}
