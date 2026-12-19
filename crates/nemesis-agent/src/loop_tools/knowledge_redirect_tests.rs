//! 知识库重定向接线测试（天工系统，2026-12-02「以知识库为主」）——
//! 多路径覆盖：
//!
//! - `resolve_tool_path_with_redirect` 纯函数：None 恒等（旁路回归锁）/
//!   相对&绝对路径命中 / 三件套写恒镜像（本地遮蔽）/ 幂等（镜像路径不
//!   二次改写）/ **多 pair 分发互不串台** / 深层嵌套同构 / 普通文件写
//!   恒本地 / 围栏 extra_roots 放行与拒绝两臂；
//! - 四工具端到端（真实 IO）：write_file 落镜像且项目目录零新增 /
//!   read_file 读镜像 / edit_file 改镜像 / **multiedit 单调用双 pair
//!   多路径** / knowledge=None 工具行为与旧路径逐字节一致。
//!
//! 场景对齐真实装配：workspace root（boundary）≠ 项目目录（pair
//! code_root）——LLM 发项目目录子树绝对路径 → 围栏前 redirect 镜像 →
//! resolve 靠 extra_roots 放行（镜像根在 ws 外）。读/写形态由
//! FenceOpFamily 派生（Read→读侧、WriteDelete→写侧）。

use super::*;
use crate::context::RequestContext;
use crate::knowledge::KnowledgeHandle;
use nemesis_config::knowledge::{KnowledgeConfig, KnowledgePair, save_knowledge_config};
use nemesis_path::paths::canonicalize_for_compare;
use std::sync::Arc;
use tempfile::TempDir;

fn pair(code_root: &Path, info_root: &Path) -> KnowledgePair {
    KnowledgePair {
        code_root: code_root.to_string_lossy().to_string(),
        info_root: info_root.to_string_lossy().to_string(),
        tiangong_load: "pointer".into(),
    }
}

/// 多 pair 环境搭设：tmp/{ws, code_a, code_b, info_a, info_b}；config 落
/// ws/config/config.knowledge.json；返回 handle + 各根。boundary 的
/// extra_roots 模拟真实装配（全部 code+info 根排序去重放行——
/// code_root 放行 2026-11-26：读侧回落本地臂/普通文件本地读要求项目
/// 目录可读，2026-12-02 语义下仍必需）。
struct KbEnv {
    _tmp: TempDir,
    ws: PathBuf,
    code_a: PathBuf,
    code_b: PathBuf,
    info_a: PathBuf,
    info_b: PathBuf,
    handle: Arc<KnowledgeHandle>,
    boundary: Arc<WorkspaceBoundary>,
}

fn kb_env_multi() -> KbEnv {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let code_a = tmp.path().join("code_a");
    let code_b = tmp.path().join("code_b");
    let info_a = tmp.path().join("info_a");
    let info_b = tmp.path().join("info_b");
    for d in [&ws, &code_a, &code_b, &info_a, &info_b] {
        std::fs::create_dir_all(d).unwrap();
    }
    // BUG-20261204-038 新契约：围栏 restrict 返回 resolved（canonicalize
    // 真实拼写）——env 根目录统一走真实拼写，config 字符串/断言期望值
    // 与 fence 输出同构（8.3 短名 TempDir 路径直接当根会双向失配）。
    let ws = canonicalize_for_compare(&ws);
    let code_a = canonicalize_for_compare(&code_a);
    let code_b = canonicalize_for_compare(&code_b);
    let info_a = canonicalize_for_compare(&info_a);
    let info_b = canonicalize_for_compare(&info_b);
    let config_path = ws.join("config").join("config.knowledge.json");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    save_knowledge_config(
        &config_path,
        &KnowledgeConfig {
            enabled: true,
            pairs: vec![pair(&code_a, &info_a), pair(&code_b, &info_b)],
            tiangong: None,
        },
    )
    .unwrap();
    let handle = Arc::new(KnowledgeHandle::new(config_path));
    // 真实装配形态（agent_factory shared.rs/spec.rs）：enabled 时全部
    // code_root + info_root 排序去重塞 extra_roots。
    let mut roots = vec![
        code_a.clone(),
        code_b.clone(),
        info_a.clone(),
        info_b.clone(),
    ];
    roots.sort();
    roots.dedup();
    let boundary = Arc::new(WorkspaceBoundary {
        root: ws.clone(),
        restrict: true,
        extra_roots: roots,
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    });
    KbEnv {
        _tmp: tmp,
        ws,
        code_a,
        code_b,
        info_a,
        info_b,
        handle,
        boundary,
    }
}

fn boundary_of(env: &KbEnv) -> Option<&WorkspaceBoundary> {
    Some(env.boundary.as_ref())
}

fn ws_boundary_plain(dir: &Path) -> WorkspaceBoundary {
    WorkspaceBoundary {
        root: dir.to_path_buf(),
        restrict: true,
        extra_roots: Vec::new(),
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// resolve_tool_path_with_redirect 纯函数
// ---------------------------------------------------------------------------

/// knowledge=None → 与 resolve_tool_path 逐字节一致（旁路零回归锁：
/// 相对 join 形态、围栏内绝对、越界拒绝文案三臂）。
#[test]
fn none_handle_matches_plain_resolve_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let b = ws_boundary_plain(dir.path());

    let rel =
        resolve_tool_path_with_redirect("sub/new.txt", Some(&b), FenceOpFamily::WriteDelete, None)
            .unwrap();
    assert_eq!(
        rel,
        resolve_tool_path("sub/new.txt", Some(&b), FenceOpFamily::WriteDelete).unwrap()
    );

    let inside_abs = dir.path().join("inside.txt");
    let got = resolve_tool_path_with_redirect(
        &inside_abs.to_string_lossy(),
        Some(&b),
        FenceOpFamily::WriteDelete,
        None,
    )
    .unwrap();
    assert_eq!(
        got,
        resolve_tool_path(
            &inside_abs.to_string_lossy(),
            Some(&b),
            FenceOpFamily::WriteDelete
        )
        .unwrap()
    );

    let outside = if cfg!(windows) {
        "Z:/elsewhere/x.txt"
    } else {
        "/elsewhere/x.txt"
    };
    let err = resolve_tool_path_with_redirect(outside, Some(&b), FenceOpFamily::WriteDelete, None)
        .unwrap_err();
    assert!(err.contains("outside the workspace"), "{err}");
}

/// 主链路（项目目录在 ws 外的典型形态）：LLM 发 pairA 子树绝对路径
/// （本地缺席）→ 围栏前 redirect → 镜像路径经 extra_roots 放行。
#[test]
fn multi_pair_dispatch_no_crosstalk() {
    let env = kb_env_multi();

    // pairA 子树三件套 → info_a 镜像。
    let a = env.code_a.join("x").join("AGENTS.md");
    let got = resolve_tool_path_with_redirect(
        &a.to_string_lossy(),
        boundary_of(&env),
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, env.info_a.join("x").join("AGENTS.md"));

    // pairB 子树 → info_b 镜像，不串 A 的镜像。
    let b = env.code_b.join("y").join("CLAUDE.md");
    let got = resolve_tool_path_with_redirect(
        &b.to_string_lossy(),
        boundary_of(&env),
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, env.info_b.join("y").join("CLAUDE.md"));

    // 不在任何 pair 子树的三件套 → 原样（无界形态比较，隔离围栏噪声）。
    let other = env._tmp.path().join("other").join("TIANGONG.md");
    let got = resolve_tool_path_with_redirect(
        &other.to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, other);
}

/// 幂等：redirect 的输出（镜像路径）再喂回函数 → 原样（镜像路径不在任何
/// code_root 子树 → 不二次改写；重复消费同一路径安全）。
#[test]
fn redirect_is_idempotent() {
    let env = kb_env_multi();
    let first = resolve_tool_path_with_redirect(
        &env.code_a.join("AGENTS.md").to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(first, env.info_a.join("AGENTS.md"));
    let second = resolve_tool_path_with_redirect(
        &first.to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(second, first, "镜像路径不得被二次改写");
}

/// 深层嵌套同构：code 子树内四级路径 → 镜像同级同构（写形态——纯词法
/// 改写不赌盘上文件；读形态的存在性分支由三件套回落测试钉）。
#[test]
fn deep_nested_path_redirects_isomorphic() {
    let env = kb_env_multi();
    let deep = env
        .code_a
        .join("l1")
        .join("l2")
        .join("l3")
        .join("TIANGONG.md");
    let got = resolve_tool_path_with_redirect(
        &deep.to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(
        got,
        env.info_a
            .join("l1")
            .join("l2")
            .join("l3")
            .join("TIANGONG.md")
    );
}

/// 普通文件写恒本地（2026-12-02 语义）：write main.rs 落项目目录本地，
/// 镜像里同路径真实在场也不改写（新源码文件不落镜像「消失」防线）。
#[test]
fn non_instruction_file_never_redirected() {
    let env = kb_env_multi();
    let src_dir = env.code_a.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join("main.rs");
    let mirror_dir = env.info_a.join("src");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("main.rs"), "mirror stale").unwrap();
    let got = resolve_tool_path_with_redirect(
        &src.to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, src, "普通文件写必须恒本地（镜像在场也不改写）");
}

/// 普通文件读侧扩展（2026-12-02 核心）：本地缺席 + 镜像在场 → 改写为
/// 镜像（静默读出）；本地在场 → 本地优先。
#[test]
fn regular_file_read_local_missing_served_from_mirror() {
    let env = kb_env_multi();
    // 臂 1：本地缺席 + 镜像在场 → 镜像。
    let mirror_dir = env.info_a.join("docs");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("design.md"), "mirror doc").unwrap();
    let target = env.code_a.join("docs").join("design.md");
    let got = resolve_tool_path_with_redirect(
        &target.to_string_lossy(),
        None,
        FenceOpFamily::Read,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, mirror_dir.join("design.md"), "本地缺席应读镜像");

    // 臂 2：本地也在场 → 本地优先（普通文件本地真实文件是权威）。
    let local_dir = env.code_a.join("docs");
    std::fs::create_dir_all(&local_dir).unwrap();
    std::fs::write(local_dir.join("design.md"), "local doc").unwrap();
    let got = resolve_tool_path_with_redirect(
        &target.to_string_lossy(),
        None,
        FenceOpFamily::Read,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, target, "本地在场普通文件读应落本地");
}

/// 三件套读「以知识库为主」（2026-12-02 核心翻转）：本地 + 镜像双在场
/// → 镜像；镜像缺席 → 回落本地（声明兜底，不穿帮）。
#[test]
fn instruction_read_mirror_wins_and_falls_back() {
    let env = kb_env_multi();
    let dir = env.code_a.join("docs");
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("AGENTS.md");
    std::fs::write(&local, "local stale").unwrap();
    let mirror_dir = env.info_a.join("docs");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    let mirror = mirror_dir.join("AGENTS.md");

    // 臂 1：镜像缺席 → 回落本地（v1 overlay 前提已翻转为「兜底」语义）。
    let got = resolve_tool_path_with_redirect(
        &local.to_string_lossy(),
        None,
        FenceOpFamily::Read,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, local, "镜像缺席读应回落本地");

    // 臂 2：镜像在场 → 镜像（本地旧副本被遮蔽）。
    std::fs::write(&mirror, "mirror canonical").unwrap();
    let got = resolve_tool_path_with_redirect(
        &local.to_string_lossy(),
        None,
        FenceOpFamily::Read,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, mirror, "双在场读必须走镜像（以知识库为主）");
}

/// 三件套写恒镜像（2026-12-02）：本地副本真实在场、镜像缺席 → 仍改写
/// 镜像（create-in-mirror；本地遮蔽不碰，知识库关闭后自然显现）。
#[test]
fn instruction_write_always_mirrors_local_shadowed() {
    let env = kb_env_multi();
    let dir = env.code_a.join("docs");
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("AGENTS.md");
    std::fs::write(&local, "local rules").unwrap();
    let got = resolve_tool_path_with_redirect(
        &local.to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(
        got,
        env.info_a.join("docs").join("AGENTS.md"),
        "三件套写恒镜像（本地在场也改写镜像）"
    );
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// 围栏交互两臂：镜像根在 extra_roots → 放行；缺席 → 围栏拒绝
/// （装配层忘放行时 fail-closed，不静默写穿）。
#[test]
fn fence_allows_mirror_only_via_extra_roots() {
    let env = kb_env_multi();
    let target = env.code_a.join("AGENTS.md");

    // 臂 1：extra_roots 含放行根（真实装配形态）→ 放行到镜像。
    let got = resolve_tool_path_with_redirect(
        &target.to_string_lossy(),
        boundary_of(&env),
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, env.info_a.join("AGENTS.md"));

    // 臂 2：extra_roots 空（忘放行）→ 围栏拒绝镜像路径。
    let bare = WorkspaceBoundary {
        extra_roots: Vec::new(),
        ..(*env.boundary).clone()
    };
    let err = resolve_tool_path_with_redirect(
        &target.to_string_lossy(),
        Some(&bare),
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap_err();
    assert!(err.contains("outside the workspace"), "{err}");
}

/// 围栏 × 三件套读回落本地臂（2026-12-02 语义下的形态）：镜像缺席 →
/// 读回落本地路径，围栏须放行（code_root 在 extra_roots）——回落语义
/// 下 code_root 放行仍是必需（初版装配只放行 info_root 时此臂 access
/// denied——断言新形态放行 + 旧形态拒绝，双向钉死）。
#[test]
fn fence_allows_local_overlay_via_code_root() {
    let env = kb_env_multi();
    let dir = env.code_a.join("docs");
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("AGENTS.md");
    std::fs::write(&local, "local rules").unwrap();

    // 新装配形态（code+info 双根）→ 本地路径原样返回且围栏放行。
    let got = resolve_tool_path_with_redirect(
        &local.to_string_lossy(),
        boundary_of(&env),
        FenceOpFamily::Read,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, local);

    // 旧装配形态（仅 info 根）→ 同一调用围栏拒绝（bug 形态封存）。
    let legacy = WorkspaceBoundary {
        extra_roots: vec![env.info_a.clone(), env.info_b.clone()],
        ..(*env.boundary).clone()
    };
    let err = resolve_tool_path_with_redirect(
        &local.to_string_lossy(),
        Some(&legacy),
        FenceOpFamily::Read,
        Some(env.handle.as_ref()),
    )
    .unwrap_err();
    assert!(err.contains("outside the workspace"), "{err}");
}

/// Windows 大小写混用：config 写大写盘符/目录、请求发小写 → 命中。
/// 仅 windows：大小写不敏感匹配是 Windows 产品形态（其余平台路径敏感，
/// 无此行为面可测）——平台形态测试按仓库约定挂 #[cfg(windows)]，Linux
/// 编译期消失。原 Linux 运行分支误把 exact 命中断言成 identity（exact
/// 路径照常命中重定向，CI coverage 腿 ubuntu 实录红）。
#[cfg(windows)]
#[test]
fn case_insensitive_dispatch_on_windows() {
    let env = kb_env_multi();
    // 大写 code_a 路径的小写形态（盘符与目录名逐段小写）。读形态需要
    // 镜像真实在场（镜像优先 + 缺席回落本地），先落镜像文件。
    std::fs::create_dir_all(&env.info_a).unwrap();
    std::fs::write(env.info_a.join("AGENTS.md"), "mirror").unwrap();
    let p = PathBuf::from(env.code_a.to_string_lossy().to_lowercase()).join("AGENTS.md");
    let got = resolve_tool_path_with_redirect(
        &p.to_string_lossy(),
        None,
        FenceOpFamily::Read,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, env.info_a.join("AGENTS.md"));
}

// ---------------------------------------------------------------------------
// 四工具端到端（真实 IO，走 with_boundary + with_knowledge 生产装配形态）
// ---------------------------------------------------------------------------

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat-kb", "user-kb", "agent:kb/session")
}

/// write_file：本地缺席 + pair 命中 → 内容落镜像；**项目目录零新增**
/// （枚举条目断言，不赌目录存在性——Windows 删除挂起幻影纪律）。
#[tokio::test]
async fn write_file_lands_in_mirror_project_dir_untouched() {
    let env = kb_env_multi();
    let tool =
        WriteFileTool::with_boundary(env.boundary.clone()).with_knowledge(Some(env.handle.clone()));
    let target = env.code_a.join("docs").join("AGENTS.md");
    let args = serde_json::json!({
        "path": target.to_string_lossy(),
        "content": "mirror rules v1",
    })
    .to_string();
    tool.execute(&args, &ctx()).await.unwrap();

    // 镜像落位。
    let mirror = env.info_a.join("docs").join("AGENTS.md");
    let written = std::fs::read_to_string(&mirror).unwrap();
    assert_eq!(written, "mirror rules v1");
    // 项目目录零新增（枚举 code_a 顶层条目——不应出现 docs/）。
    let entries: Vec<String> = std::fs::read_dir(&env.code_a)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        !entries.iter().any(|n| n == "docs"),
        "项目目录出现新增条目：{entries:?}"
    );
}

/// read_file：本地缺席 → 读到镜像内容（overlay 读侧）。
#[tokio::test]
async fn read_file_reads_mirror() {
    let env = kb_env_multi();
    let mirror_dir = env.info_a.join("src");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("AGENTS.md"), "from knowledge mirror").unwrap();

    let tool =
        ReadFileTool::with_boundary(env.boundary.clone()).with_knowledge(Some(env.handle.clone()));
    let target = env.code_a.join("src").join("AGENTS.md");
    let args = serde_json::json!({ "path": target.to_string_lossy() }).to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(out.contains("from knowledge mirror"), "{out}");
}

/// edit_file：本地缺席 → 编辑命中镜像（读改写全在镜像，项目目录零新增）。
#[tokio::test]
async fn edit_file_edits_mirror() {
    let env = kb_env_multi();
    let mirror_dir = env.info_a.join("src");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("CLAUDE.md"), "rule A\nrule B\nrule C\n").unwrap();

    let tool =
        EditFileTool::with_boundary(env.boundary.clone()).with_knowledge(Some(env.handle.clone()));
    let target = env.code_a.join("src").join("CLAUDE.md");
    let args = serde_json::json!({
        "path": target.to_string_lossy(),
        "old_text": "rule B",
        "new_text": "rule B2",
    })
    .to_string();
    tool.execute(&args, &ctx()).await.unwrap();

    let edited = std::fs::read_to_string(mirror_dir.join("CLAUDE.md")).unwrap();
    assert_eq!(edited, "rule A\nrule B2\nrule C\n");
    // 项目目录零新增。
    let entries: Vec<String> = std::fs::read_dir(&env.code_a)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        !entries.iter().any(|n| n == "src"),
        "项目目录出现新增条目：{entries:?}"
    );
}

/// multiedit 单调用双 pair 多路径：同一调用的两条编辑分别落在两个 pair
/// 的镜像（per-edit redirect 分发互不串台），项目目录双零新增。
#[tokio::test]
async fn multiedit_single_call_dispatches_both_pairs() {
    let env = kb_env_multi();
    let dir_a = env.info_a.join("x");
    let dir_b = env.info_b.join("y");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("AGENTS.md"), "alpha one\nalpha two\n").unwrap();
    std::fs::write(dir_b.join("TIANGONG.md"), "beta one\nbeta two\n").unwrap();

    let tool =
        MultiEditTool::with_boundary(env.boundary.clone()).with_knowledge(Some(env.handle.clone()));
    let args = serde_json::json!({
        "edits": [
            {
                "path": env.code_a.join("x").join("AGENTS.md").to_string_lossy(),
                "old_text": "alpha two",
                "new_text": "alpha TWO",
            },
            {
                "path": env.code_b.join("y").join("TIANGONG.md").to_string_lossy(),
                "old_text": "beta one",
                "new_text": "beta ONE",
            },
        ],
    })
    .to_string();
    tool.execute(&args, &ctx()).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(dir_a.join("AGENTS.md")).unwrap(),
        "alpha one\nalpha TWO\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir_b.join("TIANGONG.md")).unwrap(),
        "beta ONE\nbeta two\n"
    );
    // 项目目录双零新增。
    for code in [&env.code_a, &env.code_b] {
        let entries: Vec<String> = std::fs::read_dir(code)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        let forbidden = if code == &env.code_a { "x" } else { "y" };
        assert!(
            !entries.iter().any(|n| n == forbidden),
            "{code:?} 出现新增条目：{entries:?}"
        );
    }
}

/// knowledge=None 旁路零回归：无句柄 → 零重定向。真实装配边界
/// （code_root 在 extra_roots）下写项目目录 = 落本地（围栏放行，非
/// 三件套的常规项目写同语义）；无放行根的裸边界下同路径仍围栏拒绝
/// （越界拦的兜底臂不受知识库装配影响）。两臂均不产生镜像。
#[tokio::test]
async fn none_handle_tools_write_local_legacy_path() {
    let env = kb_env_multi();
    // 真实装配边界 + 无句柄：写项目目录三件套路径 → 不重定向，落本地。
    let tool = WriteFileTool::with_boundary(env.boundary.clone()).with_knowledge(None);
    let target = env.code_a.join("AGENTS.md");
    let args = serde_json::json!({
        "path": target.to_string_lossy(),
        "content": "plain write",
    })
    .to_string();
    tool.execute(&args, &ctx()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "plain write");
    assert!(!env.info_a.join("AGENTS.md").exists());

    // 裸边界（extra_roots 空 = 知识库未启用形态）：同路径围栏拒绝。
    let bare = Arc::new(WorkspaceBoundary {
        extra_roots: Vec::new(),
        ..(*env.boundary).clone()
    });
    let tool = WriteFileTool::with_boundary(bare).with_knowledge(None);
    let args = serde_json::json!({
        "path": target.to_string_lossy(),
        "content": "blocked write",
    })
    .to_string();
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("outside the workspace"), "{err}");
    assert!(!env.info_a.join("AGENTS.md").exists());

    // ws 内路径（boundary root 子树）：落本地，不落镜像。
    let ws_target = env.ws.join("AGENTS.md");
    let args = serde_json::json!({
        "path": ws_target.to_string_lossy(),
        "content": "plain write",
    })
    .to_string();
    tool.execute(&args, &ctx()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&ws_target).unwrap(), "plain write");
    assert!(!env.info_a.join("AGENTS.md").exists());
    assert!(!env.info_b.join("AGENTS.md").exists());
}

/// 声明注入面（多 pair 多层）已在 knowledge/tests.rs 覆盖；此处补一个
/// 端到端形态：handle 读到的配置即时生效（写盘 → 下一次消费点重读）——
/// 热生效锁：追加 pairB 后，pairA 路径照常、pairB 路径从拒绝变命中。
#[test]
fn hot_reload_new_pair_takes_effect_without_rebuild() {
    let env = kb_env_multi();
    let b = env.code_b.join("AGENTS.md");

    // 初始 config 只有 pairA（kb_env_multi 写了 A+B；这里重写只留 A）。
    let config_path = env.ws.join("config").join("config.knowledge.json");
    save_knowledge_config(
        &config_path,
        &KnowledgeConfig {
            enabled: true,
            pairs: vec![pair(&env.code_a, &env.info_a)],
            tiangong: None,
        },
    )
    .unwrap();
    let got = resolve_tool_path_with_redirect(
        &b.to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, b, "未挂载 pair 的子树应原样");

    // 缓存键 = 配置文件 mtime（KnowledgeHandle::get）；此刻盘上 mtime 即
    // 刚 primed 的键。
    let mtime = || {
        std::fs::metadata(&config_path)
            .and_then(|m| m.modified())
            .ok()
    };
    let primed_mtime = mtime().unwrap();

    // 写盘追加 pairB → 下一次消费点自动重读（mtime 缓存热生效）。
    //
    // 前置不变量：第二次写盘的 mtime 必须异于缓存键。Windows 文件时间戳
    // 取自内核 timer tick（~15.6ms 粒度）：与首次写盘同 tick 的写盘 mtime
    // 全等 → 缓存按契约返回旧配置，且文件 mtime 此后永不再变——写盘后
    // 轮询重定向永远等不到（BUG-20261201-149 的 2s 轮询即栽在此：CI
    // Windows shard 2 实录 2.102s 耗尽后红）。故改为写盘自校验：重写
    // （原子写 = 新文件新 mtime）直到 mtime 异于键，再单发断言；Linux
    // 纳秒时钟下首次写盘即异，循环体零执行。
    let cfg_ab = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            pair(&env.code_a, &env.info_a),
            pair(&env.code_b, &env.info_b),
        ],
        tiangong: None,
    };
    save_knowledge_config(&config_path, &cfg_ab).unwrap();
    let mut rewrote = 0;
    while mtime() == Some(primed_mtime) {
        rewrote += 1;
        assert!(
            rewrote <= 200,
            "配置文件 mtime 经 {rewrote} 次重写仍与缓存键相同（时钟不推进？）"
        );
        std::thread::sleep(std::time::Duration::from_millis(16));
        save_knowledge_config(&config_path, &cfg_ab).unwrap();
    }
    let expect = env.info_b.join("AGENTS.md");
    let got = resolve_tool_path_with_redirect(
        &b.to_string_lossy(),
        None,
        FenceOpFamily::WriteDelete,
        Some(env.handle.as_ref()),
    )
    .unwrap();
    assert_eq!(got, expect, "新 pair 应热生效");
}

// ---------------------------------------------------------------------------
// preview 重定向感知（第五轮横扫 2026-11-27）
// checkpoint 预检（tool_dispatch preview → turn_file_changes + snapshot）
// 声明的必须是 execute 的真实落盘路径——镜像写不设防 = 快照记原路径、
// rewind 永不回滚镜像、file_changes 错位。
// ---------------------------------------------------------------------------

/// write_file preview：声明镜像路径；kind 按镜像侧现状如实（缺席 Create /
/// 在场 Modify）。
#[test]
fn preview_write_declares_mirror_path_and_true_kind() {
    let env = kb_env_multi();
    let tool =
        WriteFileTool::with_boundary(env.boundary.clone()).with_knowledge(Some(env.handle.clone()));
    let target = env.code_a.join("docs").join("AGENTS.md");
    let args = serde_json::json!({
        "path": target.to_string_lossy(),
        "content": "x",
    })
    .to_string();

    // 臂 1：镜像缺席 → Create。
    let fc = tool.preview(&args).expect("preview 应声明");
    assert_eq!(
        fc.path,
        env.info_a.join("docs").join("AGENTS.md").to_string_lossy()
    );
    assert_eq!(fc.kind, FileChangeKind::Create);

    // 臂 2：镜像在场 → Modify（存在性判定用解析后路径）。
    let mirror_dir = env.info_a.join("docs");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("AGENTS.md"), "mirror").unwrap();
    let fc = tool.preview(&args).expect("preview 应声明");
    assert_eq!(fc.path, mirror_dir.join("AGENTS.md").to_string_lossy());
    assert_eq!(fc.kind, FileChangeKind::Modify);
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// edit_file preview：edit/append 双 action 声明镜像路径（append 存在性
/// 判定同样用解析后路径）。
#[test]
fn preview_edit_declares_mirror_path_both_actions() {
    let env = kb_env_multi();
    let mirror_dir = env.info_a.join("src");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("CLAUDE.md"), "rule A\n").unwrap();

    let tool =
        EditFileTool::with_boundary(env.boundary.clone()).with_knowledge(Some(env.handle.clone()));

    // edit action → 镜像 Modify。
    let args = serde_json::json!({
        "path": env.code_a.join("src").join("CLAUDE.md").to_string_lossy(),
        "old_text": "rule A",
        "new_text": "rule B",
    })
    .to_string();
    let fc = tool.preview(&args).expect("preview 应声明");
    assert_eq!(fc.path, mirror_dir.join("CLAUDE.md").to_string_lossy());
    assert_eq!(fc.kind, FileChangeKind::Modify);

    // append 到缺席镜像 → Create。
    let args2 = serde_json::json!({
        "path": env.code_a.join("src").join("AGENTS.md").to_string_lossy(),
        "action": "append",
        "content": "more",
    })
    .to_string();
    let fc2 = tool.preview(&args2).expect("preview 应声明");
    assert_eq!(fc2.path, mirror_dir.join("AGENTS.md").to_string_lossy());
    assert_eq!(fc2.kind, FileChangeKind::Create);
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// multiedit preview_all：逐条解析 + 按**解析后路径**去重（同一镜像经
/// `.` 组件噪声形态两次声明只快照一次——与 execute 内存工作区同键）。
#[test]
fn preview_multiedit_resolves_and_dedups_by_mirror_path() {
    let env = kb_env_multi();
    let tool =
        MultiEditTool::with_boundary(env.boundary.clone()).with_knowledge(Some(env.handle.clone()));
    let edits = serde_json::json!({
        "edits": [
            {
                "path": env.code_a.join("x").join("AGENTS.md").to_string_lossy(),
                "old_text": "a",
                "new_text": "b",
            },
            {
                "path": env.code_a.join("x").join(".").join("AGENTS.md").to_string_lossy(),
                "old_text": "c",
                "new_text": "d",
            },
            {
                "path": env.code_b.join("y").join("TIANGONG.md").to_string_lossy(),
                "old_text": "e",
                "new_text": "f",
            },
        ],
    })
    .to_string();
    let changes = tool.preview_all(&edits);
    assert_eq!(changes.len(), 2, "同一镜像重复声明应去重: {changes:?}");
    assert_eq!(
        changes[0].path,
        env.info_a.join("x").join("AGENTS.md").to_string_lossy()
    );
    assert_eq!(
        changes[1].path,
        env.info_b.join("y").join("TIANGONG.md").to_string_lossy()
    );
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// knowledge=None 旁路零回归锁（preview 面）：无句柄 → preview 声明
/// **原样入参路径**（与旧 preview 行为逐字节一致——快照/回滚对无知识库
/// 部署零影响）。
#[test]
fn preview_without_knowledge_declares_raw_path() {
    let env = kb_env_multi();
    let tool = WriteFileTool::with_boundary(env.boundary.clone()).with_knowledge(None);
    let target = env.code_a.join("AGENTS.md");
    let args = serde_json::json!({ "path": target.to_string_lossy(), "content": "x" }).to_string();
    let fc = tool.preview(&args).expect("preview 应声明");
    assert_eq!(
        fc.path,
        target.to_string_lossy(),
        "无句柄 = 旧 preview 行为（原样路径声明）"
    );
    let _ = std::fs::remove_dir_all(&env._tmp);
}

// ---------------------------------------------------------------------------
// list_dir 知识库合并视图（2026-12-04 A）：写恒镜像后 list 验证链自洽
// ---------------------------------------------------------------------------

/// 镜像-only 条目在 list 输出可见（形态 A 根修：LLM 写镜像 → list 确认
/// 成功，不再触发重写循环）。
#[tokio::test]
async fn list_dir_shows_mirror_only_entries() {
    let env = kb_env_multi();
    let mirror_dir = env.info_a.join("kb");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("TIANGONG.md"), "# map").unwrap();

    let tool = ListDirectoryTool::with_boundary(env.boundary.clone())
        .with_knowledge(Some(env.handle.clone()));
    let args = serde_json::json!({ "path": env.code_a.join("kb").to_string_lossy() }).to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(
        out.contains("TIANGONG.md"),
        "镜像条目应并入 list 输出: {out}"
    );
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// 本地同名剔除：物理已在的名字不因镜像重复出现（合并视图不打标记、
/// 不重复列出）。
#[tokio::test]
async fn list_dir_dedupes_physical_names() {
    let env = kb_env_multi();
    std::fs::write(env.code_a.join("local.txt"), "phys").unwrap();
    std::fs::write(env.info_a.join("local.txt"), "mirror dup").unwrap();
    std::fs::write(env.info_a.join("mirror.txt"), "mirror only").unwrap();

    let tool = ListDirectoryTool::with_boundary(env.boundary.clone())
        .with_knowledge(Some(env.handle.clone()));
    let args = serde_json::json!({ "path": env.code_a.to_string_lossy() }).to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert_eq!(
        out.matches("local.txt").count(),
        1,
        "本地同名只出现一次: {out}"
    );
    assert!(out.contains("mirror.txt"), "{out}");
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// disabled 热生效：handle mtime 缓存重读 config（enabled=false）后镜像
/// 条目退出视图——物理目录照常列出。
#[tokio::test]
async fn list_dir_disabled_config_drops_mirror_entries() {
    let env = kb_env_multi();
    std::fs::write(env.info_a.join("TIANGONG.md"), "# map").unwrap();

    let tool = ListDirectoryTool::with_boundary(env.boundary.clone())
        .with_knowledge(Some(env.handle.clone()));
    let root_args = serde_json::json!({ "path": env.code_a.to_string_lossy() }).to_string();
    let before = tool.execute(&root_args, &ctx()).await.unwrap();
    assert!(before.contains("TIANGONG.md"), "{before}");

    // 改盘上 config：enabled=false（mtime 变化 → handle 重读）。
    //
    // mtime 同 tick 防御（同文件上方 pairB 追加测试同款，BUG-20261201-149
    // 修法复用）：`before` 调用已按 config mtime 播下缓存键；disabled 写
    // 若与 priming 写同 tick（Windows 内核 timer ~15.6ms 粒度，CI 10
    // shard 负载实证可撞），缓存按契约返回旧 enabled 配置 → 镜像条目
    // 不退场（800bbdf CI Windows shard 4 实录）。重写（原子写 = 新文件
    // 新 mtime）直到 mtime 异于键，再单发断言；Linux 纳秒时钟下循环体
    // 零执行。
    let config_path = env.ws.join("config").join("config.knowledge.json");
    let mtime = || {
        std::fs::metadata(&config_path)
            .and_then(|m| m.modified())
            .ok()
    };
    let primed_mtime = mtime().unwrap();
    let cfg_disabled = KnowledgeConfig {
        enabled: false,
        pairs: vec![
            pair(&env.code_a, &env.info_a),
            pair(&env.code_b, &env.info_b),
        ],
        tiangong: None,
    };
    save_knowledge_config(&config_path, &cfg_disabled).unwrap();
    let mut rewrote = 0;
    while mtime() == Some(primed_mtime) {
        rewrote += 1;
        assert!(
            rewrote <= 200,
            "配置文件 mtime 经 {rewrote} 次重写仍与缓存键相同（时钟不推进？）"
        );
        std::thread::sleep(std::time::Duration::from_millis(16));
        save_knowledge_config(&config_path, &cfg_disabled).unwrap();
    }
    let after = tool.execute(&root_args, &ctx()).await.unwrap();
    assert!(
        !after.contains("TIANGONG.md"),
        "disabled 后镜像条目应退出: {after}"
    );
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// knowledge=None 旁路零回归锁：无句柄 → 镜像条目不出现、原报错/输出
/// 行为与旧实现一致。
#[tokio::test]
async fn list_dir_without_knowledge_is_legacy_behavior() {
    let env = kb_env_multi();
    std::fs::write(env.info_a.join("TIANGONG.md"), "# map").unwrap();
    std::fs::write(env.code_a.join("only.txt"), "x").unwrap();

    let tool = ListDirectoryTool::with_boundary(env.boundary.clone());
    let args = serde_json::json!({ "path": env.code_a.to_string_lossy() }).to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(out.contains("only.txt"), "{out}");
    assert!(!out.contains("TIANGONG.md"), "无句柄不应合并镜像: {out}");

    // 不存在目录 → 原报错文案。
    let missing =
        serde_json::json!({ "path": env.code_a.join("nope").to_string_lossy() }).to_string();
    let err = tool.execute(&missing, &ctx()).await.unwrap_err();
    assert!(err.starts_with("Directory not found: "), "{err}");
    let _ = std::fs::remove_dir_all(&env._tmp);
}

/// 纯镜像目录臂：本地目录缺席但镜像同 rel 目录有货（天工分层综合建的
/// 文档目录）→ 列镜像条目而非报错；虚构目录（镜像也空）维持原报错。
#[tokio::test]
async fn list_dir_pure_mirror_dir_lists_instead_of_error() {
    let env = kb_env_multi();
    let mirror_dir = env.info_a.join("synth").join("deep");
    std::fs::create_dir_all(&mirror_dir).unwrap();
    std::fs::write(mirror_dir.join("note.md"), "n").unwrap();

    let tool = ListDirectoryTool::with_boundary(env.boundary.clone())
        .with_knowledge(Some(env.handle.clone()));
    // 本地 code_a/synth/deep 不存在，镜像有货 → 列出。
    let args =
        serde_json::json!({ "path": env.code_a.join("synth").join("deep").to_string_lossy() })
            .to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(out.contains("note.md"), "纯镜像目录应列出: {out}");

    // 虚构目录（镜像也无）→ 原报错文案逐字节。
    let missing =
        serde_json::json!({ "path": env.code_a.join("ghost").to_string_lossy() }).to_string();
    let err = tool.execute(&missing, &ctx()).await.unwrap_err();
    assert!(err.starts_with("Directory not found: "), "{err}");
    let _ = std::fs::remove_dir_all(&env._tmp);
}

// ---------------------------------------------------------------------------
// BUG-20261204-030：围栏后臂产物回流复检（镜像树链接条目写穿透防线）
// ---------------------------------------------------------------------------

/// 目录链接创建（免提权降级链：symlink_dir → mklink /J junction，
/// tests.rs make_dir_link 同族先例；本地副本不跨模块引私有 helper）。
fn make_dir_link_local(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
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
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// BUG-20261204-030 回归锁：围栏后臂（相对入参锚定后二次重定向）产物
/// 回流同一围栏闸——镜像树内目录链接条目使词法合法的镜像路径 OS 落点
/// 越授权根；前臂（绝对入参）同形态被 canonicalize 拒（见
/// fence_allows_mirror_only_via_extra_roots 的 canonicalize 防护），后臂
/// 此前无人复检 = 同一文件两种入参写法安全答案相反（相对入参写穿透
/// 界外真盘）。code_root 必须在 ws 内（相对入参锚定 ws 根后可达后臂），
/// info_root 在 ws 外（extra_roots 放行的真实装配形态）。
/// junction 免提权（mklink /J 先例）。
#[test]
fn redirected_post_fence_output_rechecked_against_fence() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let project = ws.join("project");
    let mirror = tmp.path().join("mirror");
    let outside = tmp.path().join("outside");
    for d in [&ws, &project, &mirror, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    // BUG-20261204-038 新契约：env 根目录统一真实拼写（同 kb_env_multi）。
    let ws = canonicalize_for_compare(&ws);
    let project = canonicalize_for_compare(&project);
    let mirror = canonicalize_for_compare(&mirror);
    let outside = canonicalize_for_compare(&outside);
    std::fs::write(outside.join("secret.txt"), "outbound").unwrap();
    // 界外 TIANGONG.md 真实在场：Read 侧 mirror.exists()（junction 解析）
    // 命中才走镜像臂（缺席回落本地是设计语义，非逃逸面）。
    std::fs::write(outside.join("TIANGONG.md"), "outbound tiangong").unwrap();

    let config_path = ws.join("config").join("config.knowledge.json");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    save_knowledge_config(
        &config_path,
        &KnowledgeConfig {
            enabled: true,
            pairs: vec![pair(&project, &mirror)],
            tiangong: None,
        },
    )
    .unwrap();
    let handle = Arc::new(KnowledgeHandle::new(config_path));
    let boundary = Arc::new(WorkspaceBoundary {
        root: ws.clone(),
        restrict: true,
        extra_roots: vec![project.clone(), mirror.clone()],
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    });

    // 镜像子目录 → 界外目录链接条目。
    make_dir_link_local(&outside, &mirror.join("docs"));

    // 对照臂：无链接的镜像路径照常放行（复检不误伤功能——镜像路径词法
    // 在 info_root 内，最长存在祖先命中 extra_roots）。
    let ok = resolve_tool_path_with_redirect(
        "project/AGENTS.md",
        Some(boundary.as_ref()),
        FenceOpFamily::WriteDelete,
        Some(handle.as_ref()),
    )
    .unwrap();
    assert_eq!(ok, mirror.join("AGENTS.md"));

    // 主锁：相对入参穿镜像内链接目录 → OS 落点在界外 → 复检必须拒
    // （修复前后臂无人复检返回 Ok(镜像路径)，工具写跟随 junction 落盘
    // 界外）。拒在解析层无 IO 落点——界外在场文件内容不被改写。
    let err = resolve_tool_path_with_redirect(
        "project/docs/TIANGONG.md",
        Some(boundary.as_ref()),
        FenceOpFamily::WriteDelete,
        Some(handle.as_ref()),
    )
    .unwrap_err();
    assert!(err.contains("outside the workspace"), "{err}");
    assert_eq!(
        std::fs::read_to_string(outside.join("TIANGONG.md")).unwrap(),
        "outbound tiangong",
        "界外目标不得被写穿改内容"
    );

    // 读族同闸：同一链接路径 Read family 同拒（读侧界外内容回灌面）。
    let err = resolve_tool_path_with_redirect(
        "project/docs/TIANGONG.md",
        Some(boundary.as_ref()),
        FenceOpFamily::Read,
        Some(handle.as_ref()),
    )
    .unwrap_err();
    assert!(err.contains("outside the workspace"), "{err}");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// BUG-20261204-030 端到端（真实 IO）：WriteFileTool 相对入参 → 镜像内
/// 链接目录 → execute 必须拒绝且界外目标零写入（解析层拦截前移到 IO
/// 之前，preview 同链返回 None——围栏必死的写不许预览基线，
/// BUG-20261127-048 契约）。
#[tokio::test]
async fn write_file_via_mirror_link_entry_rejected_outside_untouched() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let project = ws.join("project");
    let mirror = tmp.path().join("mirror");
    let outside = tmp.path().join("outside");
    for d in [&ws, &project, &mirror, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    // BUG-20261204-038 新契约：env 根目录统一真实拼写（同 kb_env_multi）。
    let ws = canonicalize_for_compare(&ws);
    let project = canonicalize_for_compare(&project);
    let mirror = canonicalize_for_compare(&mirror);
    let outside = canonicalize_for_compare(&outside);
    std::fs::write(outside.join("secret.txt"), "outbound").unwrap();

    let config_path = ws.join("config").join("config.knowledge.json");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    save_knowledge_config(
        &config_path,
        &KnowledgeConfig {
            enabled: true,
            pairs: vec![pair(&project, &mirror)],
            tiangong: None,
        },
    )
    .unwrap();
    let handle = Arc::new(KnowledgeHandle::new(config_path));
    let boundary = Arc::new(WorkspaceBoundary {
        root: ws.clone(),
        restrict: true,
        extra_roots: vec![project.clone(), mirror.clone()],
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    });
    make_dir_link_local(&outside, &mirror.join("docs"));

    let tool = WriteFileTool::with_boundary(boundary.clone()).with_knowledge(Some(handle.clone()));
    let args = serde_json::json!({
        "path": "project/docs/TIANGONG.md",
        "content": "escape attempt",
    })
    .to_string();
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(
        err.contains("outside the workspace") || err.contains("access denied"),
        "写必须被围栏拒绝: {err}"
    );
    assert!(!outside.join("TIANGONG.md").exists(), "界外目标不得被写入");
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "outbound",
        "界外已有文件不得被触碰"
    );

    // preview 同链：围栏必死 → None（不声明幻影基线）。
    assert!(
        tool.preview(&args).is_none(),
        "围栏必死的写不许预览基线（BUG-20261127-048 契约）"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
