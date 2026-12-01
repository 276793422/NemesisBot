//! session_home 单测：分配 / 解析 / fork 复制三面。
//!
//! meta 侧车经 path 单例落真实 home 的 `logs/session_logs/`——沿用本 crate
//! 测试惯例（session/tests.rs 同款）：uuid 唯一键防碰撞 + delete_chat_log
//! 清 jsonl（meta 侧车不删，与既有测试一致，体积可忽略）。

use std::path::PathBuf;

use super::*;

/// 存量扁平会话位（typed(None) 显式表达）。2026-11-30 实体 home 收口后
/// `resolve_agent_home_in_workspace` 已改指 `agents/agent/` 实体段——会话
/// 夹具（存量扁平绑定）一律经本 helper，不跟随实体收口漂移。
fn flat_session_home(ws: &std::path::Path, id: &str) -> PathBuf {
    nemesis_path::resolve_typed_agent_home_in_workspace(ws, None, id)
}

fn unique_key(prefix: &str) -> String {
    format!("test:sesshome:{}:{}", prefix, uuid::Uuid::new_v4().simple())
}

#[test]
fn test_assign_and_resolve_roundtrip() {
    let key = unique_key("roundtrip");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    let id = assign_session_home(&workspace, &key).expect("assign should succeed");
    assert!(!id.is_empty());

    // 幂等：第二次分配返回同一 id（不覆盖）。
    let id2 = assign_session_home(&workspace, &key).expect("re-assign should succeed");
    assert_eq!(id, id2);

    // 解析面：id + home 路径都按绑定走。
    assert_eq!(resolve_home_agent_id(&key).as_deref(), Some(id.as_str()));
    let home = resolve_session_home(&workspace, &key).expect("bound session resolves");
    assert_eq!(
        home,
        workspace.join("agents").join(&id).join("home"),
        "home 路径 = <workspace>/agents/<id>/home"
    );
    // 分配即物化：目录在（幂等 create_dir_all，fork/消费方/验收面无需特判）。
    assert!(home.is_dir(), "assign 后 home 目录已物化");
}

#[test]
fn test_resolve_unbound_is_none() {
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    // 从未写过的键：meta 缺席 → None。
    let never = unique_key("never");
    assert!(resolve_home_agent_id(&never).is_none());
    assert!(resolve_session_home(&workspace, &never).is_none());

    // 有 meta 但没绑定锚（存量会话形态，如只写过项目绑定）：照旧 None
    // （lenient 契约）。v3 定形后 append_chat_log 会建锚 meta（记录面
    // 树内收敛的第一步），「meta 无锚」形态改用项目绑定写 meta 构造。
    let legacy = unique_key("legacy");
    crate::chat_log::write_session_project(&legacy, "proj-legacy", "/tmp/proj-legacy");
    assert!(resolve_home_agent_id(&legacy).is_none());
    assert!(resolve_session_home(&workspace, &legacy).is_none());
}

#[test]
fn test_fork_copy_source_unbound_is_lenient_noop() {
    let source = unique_key("fork-src-unbound");
    let new_key = unique_key("fork-new-unbound");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    // 源未绑定（存量形态）= 新会话同样不绑定，行为对齐源。
    let result = fork_copy_session_home(&workspace, &source, &new_key)
        .expect("lenient no-op should not fail");
    assert!(result.is_none());
    assert!(resolve_home_agent_id(&new_key).is_none());
}

#[test]
fn test_fork_copy_copies_tree_and_preserves_cut() {
    let source = unique_key("fork-src-bound");
    let new_key = unique_key("fork-new-bound");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    // 源绑定 + 资产树（嵌套目录 + 内容 + unicode 文件名）+ 全量记录面。
    let src_id = assign_session_home(&workspace, &source).expect("assign source");
    let src_home = flat_session_home(&workspace, &src_id);
    std::fs::create_dir_all(src_home.join("uploads").join("nested")).unwrap();
    std::fs::create_dir_all(src_home.join("images")).unwrap();
    std::fs::write(src_home.join("uploads").join("a.txt"), "hello uploads").unwrap();
    std::fs::write(
        src_home.join("uploads").join("nested").join("b.md"),
        "# 深层",
    )
    .unwrap();
    std::fs::write(src_home.join("images").join("图片.png"), "png-bytes").unwrap();
    // 源全量 jsonl + store 快照——旧整树复制形态会把它们带进新 home：
    // jsonl 遮蔽 fork 切断行（读侧树内优先命中复制副本，分支拿到未切断的
    // 源全量历史）、session.json 遮蔽新 store——v3 批次 1 实测回归，本
    // 测试即其回归锁。
    std::fs::write(
        src_home.join("chat_log.jsonl"),
        "{\"role\":\"user\",\"content\":\"t1\"}\n\
         {\"role\":\"assistant\",\"content\":\"a1\"}\n\
         {\"role\":\"user\",\"content\":\"t2\"}\n",
    )
    .unwrap();
    std::fs::write(src_home.join("session.json"), "{\"source\":true}").unwrap();

    // 新会话预锚（模拟 fork_session_opts 锚继承前置 + jsonl 首写定形）：
    // 独立 uuid + 切断 jsonl（1 行）已落新 home。
    let new_id = uuid::Uuid::new_v4().simple().to_string();
    crate::chat_log::write_session_home_anchor(&new_key, &new_id, None);
    assign_session_home(&workspace, &new_key).expect("materialize new home");
    let new_home = flat_session_home(&workspace, &new_id);
    let cut_row = "{\"role\":\"user\",\"content\":\"t1-cut\"}\n";
    std::fs::write(new_home.join("chat_log.jsonl"), cut_row).unwrap();

    let returned = fork_copy_session_home(&workspace, &source, &new_key)
        .expect("copy should succeed")
        .expect("source bound → new bound");

    // 复用新会话既有锚（不另铸 uuid、不改锚——改锚 = 切断树成孤儿）。
    assert_eq!(returned, new_id);
    assert_ne!(new_id, src_id);

    // 资产合并复制。
    assert_eq!(
        std::fs::read_to_string(new_home.join("uploads").join("a.txt")).unwrap(),
        "hello uploads"
    );
    assert_eq!(
        std::fs::read_to_string(new_home.join("uploads").join("nested").join("b.md")).unwrap(),
        "# 深层"
    );
    assert_eq!(
        std::fs::read_to_string(new_home.join("images").join("图片.png")).unwrap(),
        "png-bytes"
    );
    // 记录集排除：切断 jsonl 不被源全量副本遮蔽（fork 切断保真）。
    assert_eq!(
        std::fs::read_to_string(new_home.join("chat_log.jsonl")).unwrap(),
        cut_row
    );
    // session.json 同样不随 fork 带走（防源 store 遮蔽新 store）。
    assert!(!new_home.join("session.json").exists());
    // 新会话解析面按新锚走。
    assert_eq!(
        resolve_session_home(&workspace, &new_key),
        Some(PathBuf::from(&new_home))
    );
    // 源树原样保留（fork 不动源）。
    assert!(src_home.join("uploads").join("a.txt").is_file());
    assert!(src_home.join("chat_log.jsonl").is_file());
}

#[test]
fn test_fork_copy_source_bound_dir_absent_creates_fresh_home() {
    let source = unique_key("fork-src-ghost");
    let new_key = unique_key("fork-new-ghost");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    // 绑定在但目录缺席（人工删除/迁移残留）：新会话绑定全新空 home。
    let src_id = assign_session_home(&workspace, &source).expect("assign source");
    // 模拟「目录缺席」：删掉物化目录（绑定仍在 meta）。
    let src_home = flat_session_home(&workspace, &src_id);
    std::fs::remove_dir_all(&src_home).unwrap();
    assert!(!src_home.is_dir());

    let new_id = fork_copy_session_home(&workspace, &source, &new_key)
        .expect("ghost branch should succeed")
        .expect("new session bound");

    let dst_home = flat_session_home(&workspace, &new_id);
    assert!(dst_home.is_dir(), "全新空 home 已物化");
    assert_ne!(new_id, src_id);
}

#[test]
fn test_assign_dir_create_failure_is_err() {
    // 失败路径防线：workspace 是个文件（目录建不出来）= Err——绑定假成功
    // 防线（meta 已写但目录缺席的场景被 Err 诚实暴露，调用方按 lenient
    // 处理时不产出「读不到的绑定」）。
    let key = unique_key("fail-path");
    let ws = tempfile::tempdir().unwrap();
    let file_ws = ws.path().join("not-a-dir");
    std::fs::write(&file_ws, "i am a file").unwrap();

    let result = assign_session_home(&file_ws, &key);
    assert!(result.is_err(), "目录创建失败必须 Err");
}

#[test]
fn test_tampered_home_agent_id_is_rejected() {
    // BUG-20261112-116 红绿：meta 是 workspace 内文件（LLM 经 write_file
    // 可触达），home_agent_id 形态不受控时直接拼 <workspace>/agents/<id>/
    // home 会把 meta 污染升级成路径越界（plans 写放行锚点、uploads/images
    // 落盘、memory 域同源跟随，且内部 fs 写不经 WorkspaceBoundary）。
    // 解析点强制受控 uuid simple 形态：污染 = None（lenient 降级）。
    let key = unique_key("tampered");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    for evil in [
        "../../../evil",                     // 相对越界链
        "..\\..\\evil",                      // Windows 分隔符越界
        "sub\\dir",                          // 分隔符注入
        "0123456789abcdef0123456789abcdefX", // 33 位（长度不符）
        "0123456789ABCDEF0123456789ABCDEF",  // 大写 hex（非生成形态）
        "not-a-uuid-at-all",                 // 任意短串
    ] {
        crate::chat_log::write_session_home_agent(&key, evil);
        assert!(
            resolve_home_agent_id(&key).is_none(),
            "污染形态 {evil:?} 必须被拒"
        );
        assert!(
            resolve_session_home(&workspace, &key).is_none(),
            "污染形态 {evil:?} 不得解析出 home 路径"
        );
    }

    // 合法生成形态照常通过（uuid simple：32 位小写 hex）。
    let good = uuid::Uuid::new_v4().simple().to_string();
    crate::chat_log::write_session_home_agent(&key, &good);
    assert_eq!(resolve_home_agent_id(&key).as_deref(), Some(good.as_str()));
    let home = resolve_session_home(&workspace, &key).expect("合法绑定照常解析");
    assert_eq!(home, workspace.join("agents").join(&good).join("home"));
}

#[test]
fn test_memory_domain_fork_bound_is_home_vector() {
    // fork 血缘 + home 绑定 → 独立记忆域 <home>/memory/memory_vector。
    let key = unique_key("mem-fork");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    assign_session_home(&workspace, &key).expect("assign");
    crate::chat_log::write_session_parent(&key, "test:parent-key", 3);

    let home = resolve_session_home(&workspace, &key).expect("bound");
    assert_eq!(
        resolve_session_memory_domain(&workspace, &key),
        Some(home.join("memory").join("memory_vector")),
        "fork 产物记忆域 = <home>/memory/memory_vector"
    );
}

#[test]
fn test_memory_domain_bound_without_lineage_is_none() {
    // 绑定但无 fork 血缘（普通新会话）= None（主域/项目域不变，行为零变化）。
    let key = unique_key("mem-plain");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    assign_session_home(&workspace, &key).expect("assign");
    assert!(resolve_session_memory_domain(&workspace, &key).is_none());
}

#[test]
fn test_memory_domain_unbound_or_lineage_only_is_none() {
    // 未绑定（存量会话）与只有血缘没绑定（fork 但 copy lenient 跳过）都 =
    // None——两条件必须同时成立才分域。
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    // 存量：连 meta 都没有。
    let never = unique_key("mem-never");
    assert!(resolve_session_memory_domain(&workspace, &never).is_none());

    // 只有血缘：meta 带 parent 但无 home 绑定锚 → None（分域双条件：
    // parent + 绑定同时成立）。v3 定形后 append_chat_log 会建锚，「纯
    // 血缘无绑定」形态直接写 parent meta 构造，不落 jsonl。
    let lineage_only = unique_key("mem-lineage-only");
    crate::chat_log::write_session_parent(&lineage_only, "test:parent-key", 0);
    assert!(resolve_session_memory_domain(&workspace, &lineage_only).is_none());
}

// --- v3 批次 4（新① 存量双轨 + ④ worker 归置）：私有池家族扩面 ---
// fork 血缘之外，`home_type` 在 {project, cluster} 集合的绑定会话同样落
// 会话私有池；其余类型段（含 chat）与缺席（存量扁平绑定）恒 None。

#[test]
fn test_memory_domain_new_project_session_is_home_vector() {
    // 新建项目会话（home_type=project，批次 1/2 分配点写齐）→ 会话私有
    // 池。存量双轨的另一臂（存量项目会话 home_type 缺席 = None → 调用方
    // 回落项目 agent 镜像域）由 mem-plain（绑定无类型段 = None）钉住。
    let key = unique_key("mem-proj");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    assign_session_home(&workspace, &key).expect("assign");
    crate::chat_log::write_session_home_type(
        &key,
        nemesis_path::session_kind::PROJECT_TYPE_SEGMENT,
    );

    let home = resolve_session_home(&workspace, &key).expect("bound");
    assert_eq!(
        resolve_session_memory_domain(&workspace, &key),
        Some(home.join("memory").join("memory_vector")),
        "新建项目会话记忆域 = 会话私有池 <home>/memory/memory_vector"
    );
}

#[test]
fn test_memory_domain_new_cluster_worker_session_is_home_vector() {
    // 新建 cluster worker 会话（home_type=cluster，B 端复合键
    // cluster_rpc:{node}/{chat} 经批次 2 写侧定形写齐）→ 会话私有池
    // （④：worker store/forget 不再泄进本地用户全局池）。
    let key = unique_key("mem-worker");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    assign_session_home(&workspace, &key).expect("assign");
    crate::chat_log::write_session_home_type(&key, "cluster");

    let home = resolve_session_home(&workspace, &key).expect("bound");
    assert_eq!(
        resolve_session_memory_domain(&workspace, &key),
        Some(home.join("memory").join("memory_vector")),
        "新建 worker 会话记忆域 = 会话私有池 <home>/memory/memory_vector"
    );
}

#[test]
fn test_memory_domain_typed_chat_session_stays_global() {
    // 新建普通会话（home_type=chat 在位）恒 None → 全局池。类型段在位
    // ≠ 私有池——私有池家族是显式集合 {fork 血缘, project, cluster}，
    // 验收线「普通会话全局池」不被扩面误伤。
    let key = unique_key("mem-chat-typed");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    assign_session_home(&workspace, &key).expect("assign");
    crate::chat_log::write_session_home_type(&key, "chat");
    assert!(
        resolve_session_memory_domain(&workspace, &key).is_none(),
        "新建 chat 会话必须维持全局池（None）"
    );
}

// --- 2026-11-16 污染修复：存量项目资产树惰性迁移 ---

#[test]
fn test_migrate_stale_project_home_moves_tree_back() {
    let key = unique_key("migrate-move");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();
    let project_dir = ws.path().join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();

    // 存量形态：绑定在 + meta 带 project_path + 树长在项目目录
    // （bug 版分配点的产物）。
    let id = assign_session_home(&workspace, &key).expect("assign");
    crate::chat_log::write_session_project(&key, "proj-1", &project_dir.to_string_lossy());
    let legacy_home = flat_session_home(&project_dir, &id);
    // 把树手工搬到项目目录（模拟存量）。
    std::fs::create_dir_all(legacy_home.join("uploads")).unwrap();
    std::fs::write(legacy_home.join("uploads").join("a.png"), "png").unwrap();
    std::fs::remove_dir_all(flat_session_home(&workspace, &id)).unwrap();

    migrate_stale_project_session_home(&workspace, &key);

    // 树已回主 workspace，内容完整。
    let main_home = flat_session_home(&workspace, &id);
    assert_eq!(
        std::fs::read_to_string(main_home.join("uploads").join("a.png")).unwrap(),
        "png"
    );
    // 项目侧旧树与空壳骨架已归位（remove_dir 只删空目录）。
    assert!(!legacy_home.exists(), "项目侧旧 home 已搬走");
    assert!(
        !project_dir.join("agents").join(&id).exists(),
        "项目侧 agents/<id> 空壳已摘"
    );
    assert!(
        !project_dir.join("agents").exists(),
        "项目侧 agents/ 空壳已摘"
    );
    // 幂等：再跑一次 no-op（主树已在）。
    migrate_stale_project_session_home(&workspace, &key);
    assert!(main_home.join("uploads").join("a.png").is_file());
}

#[test]
fn test_migrate_preserves_user_files_in_project_agents_dir() {
    // 用户项目目录里自己的 `agents/` 内容永不触碰：迁移只摘**空**壳。
    let key = unique_key("migrate-keep");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();
    let project_dir = ws.path().join("proj");
    std::fs::create_dir_all(project_dir.join("agents")).unwrap();
    std::fs::write(project_dir.join("agents").join("README.md"), "user file").unwrap();

    let id = assign_session_home(&workspace, &key).expect("assign");
    crate::chat_log::write_session_project(&key, "proj-1", &project_dir.to_string_lossy());
    let legacy_home = flat_session_home(&project_dir, &id);
    std::fs::create_dir_all(&legacy_home).unwrap();
    std::fs::write(legacy_home.join("x.txt"), "x").unwrap();
    std::fs::remove_dir_all(flat_session_home(&workspace, &id)).unwrap();

    migrate_stale_project_session_home(&workspace, &key);

    // 树搬回；项目侧 agents/ 保留（README.md 是用户文件，非空壳）。
    let main_home = flat_session_home(&workspace, &id);
    assert!(main_home.join("x.txt").is_file());
    assert_eq!(
        std::fs::read_to_string(project_dir.join("agents").join("README.md")).unwrap(),
        "user file"
    );
}

#[test]
fn test_migrate_noop_when_unbound_or_no_project_or_no_legacy_tree() {
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    // 未绑定：no-op。
    let unbound = unique_key("migrate-unbound");
    migrate_stale_project_session_home(&workspace, &unbound); // 不炸即过

    // 绑定但 meta 无 project_path：no-op。
    let no_proj = unique_key("migrate-noproj");
    assign_session_home(&workspace, &no_proj).expect("assign");
    migrate_stale_project_session_home(&workspace, &no_proj);

    // 绑定 + project_path 但项目侧无树（未受污染的普通会话）：no-op。
    let clean = unique_key("migrate-clean");
    let project_dir = ws.path().join("proj2");
    std::fs::create_dir_all(&project_dir).unwrap();
    assign_session_home(&workspace, &clean).expect("assign");
    crate::chat_log::write_session_project(&clean, "proj-2", &project_dir.to_string_lossy());
    migrate_stale_project_session_home(&workspace, &clean);
    // 主树原样在（没有被误删/误搬）。
    assert!(
        flat_session_home(
            &workspace,
            resolve_home_agent_id(&clean).as_deref().unwrap()
        )
        .is_dir()
    );
}

#[test]
fn test_assign_triggers_migration_in_idempotent_branch() {
    // 消息路径钩子：assign 幂等分支（admission/binding 每消息都走）顺带
    // 迁移——升级后首条消息就能把存量树搬回，无需等 sessions.list。
    let key = unique_key("migrate-assign");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();
    let project_dir = ws.path().join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();

    let id = assign_session_home(&workspace, &key).expect("assign");
    crate::chat_log::write_session_project(&key, "proj-1", &project_dir.to_string_lossy());
    let legacy_home = flat_session_home(&project_dir, &id);
    std::fs::create_dir_all(legacy_home.join("images")).unwrap();
    std::fs::write(legacy_home.join("images").join("img.png"), "png").unwrap();
    std::fs::remove_dir_all(flat_session_home(&workspace, &id)).unwrap();

    let id2 = assign_session_home(&workspace, &key).expect("re-assign triggers migrate");
    assert_eq!(id, id2);
    let main_home = flat_session_home(&workspace, &id);
    assert!(main_home.join("images").join("img.png").is_file());
    assert!(!legacy_home.exists());
}

#[test]
fn test_fork_migrates_stale_source_before_copy() {
    // fork 前迁移：源是存量项目树形态时，fork 复制不误判空 home。
    let source = unique_key("fork-migrate-src");
    let new_key = unique_key("fork-migrate-new");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();
    let project_dir = ws.path().join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();

    let src_id = assign_session_home(&workspace, &source).expect("assign source");
    crate::chat_log::write_session_project(&source, "proj-1", &project_dir.to_string_lossy());
    let legacy_home = flat_session_home(&project_dir, &src_id);
    std::fs::create_dir_all(legacy_home.join("uploads")).unwrap();
    std::fs::write(legacy_home.join("uploads").join("asset.bin"), "asset").unwrap();
    std::fs::remove_dir_all(flat_session_home(&workspace, &src_id)).unwrap();

    // 新会话预锚（fork 主链定形模拟）——fork_copy 按新会话自身锚落资产。
    let new_anchor = uuid::Uuid::new_v4().simple().to_string();
    crate::chat_log::write_session_home_anchor(&new_key, &new_anchor, None);
    assign_session_home(&workspace, &new_key).expect("materialize new home");

    let new_id = fork_copy_session_home(&workspace, &source, &new_key)
        .expect("fork should succeed")
        .expect("source assets carried after migration");
    assert_eq!(new_id, new_anchor, "复用新会话既有锚");
    let dst_home = flat_session_home(&workspace, &new_id);
    assert_eq!(
        std::fs::read_to_string(dst_home.join("uploads").join("asset.bin")).unwrap(),
        "asset"
    );
    // 源树也已迁回主 workspace（fork 附带完成迁移）。
    let src_home = flat_session_home(&workspace, &src_id);
    assert!(src_home.join("uploads").join("asset.bin").is_file());
    assert!(!legacy_home.exists());
}

// --- 2026-11-17 todo 污染修复：存量项目 todo 文件惰性迁移 ---

#[test]
fn test_migrate_stale_project_todo_moves_file_back() {
    let key = unique_key("todo-move");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();
    let project_dir = ws.path().join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();

    // 存量形态：meta 带 project_path + todo 长在项目目录 sessions/。
    crate::chat_log::write_session_project(&key, "proj-t1", &project_dir.to_string_lossy());
    let legacy = nemesis_path::session_todo_file_in_workspace(&project_dir, &key);
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, r#"[{"content":"t1","status":"pending"}]"#).unwrap();

    migrate_stale_project_session_todo(&workspace, &key);

    let main_todo = nemesis_path::session_todo_file_in_workspace(&workspace, &key);
    assert_eq!(
        std::fs::read_to_string(&main_todo).unwrap(),
        r#"[{"content":"t1","status":"pending"}]"#,
        "todo 内容完整搬回主 workspace"
    );
    assert!(!legacy.exists(), "项目侧旧 todo 已搬走");
    assert!(
        !project_dir.join("sessions").exists(),
        "项目侧 sessions/ 空壳已摘（用户工作树归位）"
    );
    // 幂等：再跑一次 no-op。
    migrate_stale_project_session_todo(&workspace, &key);
    assert!(main_todo.is_file());
}

#[test]
fn test_migrate_todo_main_wins_removes_stale_project_copy() {
    let key = unique_key("todo-win");
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();
    let project_dir = ws.path().join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();

    crate::chat_log::write_session_project(&key, "proj-t2", &project_dir.to_string_lossy());
    // 双侧都在：主侧是修复后的新态（恒胜），项目侧是修复前旧态（清）。
    let main_todo = nemesis_path::session_todo_file_in_workspace(&workspace, &key);
    std::fs::create_dir_all(main_todo.parent().unwrap()).unwrap();
    std::fs::write(&main_todo, r#"[{"content":"new","status":"in_progress"}]"#).unwrap();
    let legacy = nemesis_path::session_todo_file_in_workspace(&project_dir, &key);
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, r#"[{"content":"old","status":"pending"}]"#).unwrap();

    migrate_stale_project_session_todo(&workspace, &key);

    assert_eq!(
        std::fs::read_to_string(&main_todo).unwrap(),
        r#"[{"content":"new","status":"in_progress"}]"#,
        "主侧内容原样保留"
    );
    assert!(!legacy.exists(), "项目侧旧态文件被顺手清理");
    assert!(
        !project_dir.join("sessions").exists(),
        "项目侧 sessions/ 空壳已摘"
    );
}

#[test]
fn test_migrate_todo_noop_without_project_meta_or_legacy() {
    let ws = tempfile::tempdir().unwrap();
    let workspace = ws.path().to_path_buf();

    // meta 无 project_path（普通对话组会话）：no-op 不炸。
    let no_proj = unique_key("todo-noproj");
    migrate_stale_project_session_todo(&workspace, &no_proj);

    // meta 带 project_path 但项目侧无文件（未受污染 / 已迁移过）：no-op，
    // 主侧原样、项目目录不长 sessions/。
    let clean = unique_key("todo-clean");
    let project_dir = ws.path().join("proj2");
    std::fs::create_dir_all(&project_dir).unwrap();
    crate::chat_log::write_session_project(&clean, "proj-t3", &project_dir.to_string_lossy());
    let main_todo = nemesis_path::session_todo_file_in_workspace(&workspace, &clean);
    std::fs::create_dir_all(main_todo.parent().unwrap()).unwrap();
    std::fs::write(&main_todo, "[]").unwrap();
    migrate_stale_project_session_todo(&workspace, &clean);
    assert_eq!(std::fs::read_to_string(&main_todo).unwrap(), "[]");
    assert!(!project_dir.join("sessions").exists());
}

// —— v3 批次 2（A1 统一收口：get_or_create_session_home）——

/// 新会话臂：分配档键 get-or-create = Some(树内 home) + meta 类型段写齐
/// + 目录物化；幂等二调同路径（typed 锚齐全快路径零副作用）。
#[test]
fn test_get_or_create_shapes_fresh_session_into_tree() {
    let key = unique_key("goc-fresh");
    let home = get_or_create_session_home(&key).expect("分配档新会话必须进树");
    let id = resolve_home_agent_id(&key).expect("锚已绑");
    let rel = std::path::PathBuf::from("agents")
        .join("chat")
        .join(&id)
        .join("home");
    assert!(
        home.ends_with(&rel),
        "树内 home 形态（test: 未知前缀 → chat 分类）: {}",
        home.display()
    );
    assert_eq!(
        crate::chat_log::read_session_meta_full(&key)
            .unwrap()
            .home_type
            .as_deref(),
        Some("chat"),
        "类型段在分配点写齐（不等首次 append 兜底）"
    );
    assert!(home.is_dir(), "get-or-create 即物化");
    assert_eq!(
        get_or_create_session_home(&key),
        Some(home),
        "幂等二调同路径"
    );
}

/// 存量平面臂：平面 jsonl 已在场的会话 get-or-create = None——拍板 4
/// 原地承诺（不写类型段、不搬树、不动存量文件）。
#[test]
fn test_get_or_create_existing_flat_session_stays_flat() {
    let key = unique_key("goc-flat");
    // 先强制单例重定向（test_home 闭环）——注意不能拿写侧路径函数
    // （log_path 带内联定形）当探针：它会把键当场定形，污染存量夹具。
    crate::test_home::ensure_redirected();
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let flat = nemesis_path::default_path_manager()
        .sessions_log_dir()
        .join(format!("{safe}.jsonl"));
    std::fs::create_dir_all(flat.parent().unwrap()).unwrap();
    std::fs::write(&flat, "{\"role\":\"user\",\"content\":\"存量行\"}\n").unwrap();
    // 历史分配形态：锚 id 在、类型段缺席。
    crate::chat_log::write_session_home_agent(&key, "0f3a9c2e8b7d4e1aa2c4d5e6f7081923");

    assert_eq!(get_or_create_session_home(&key), None, "存量平面不进树");
    assert_eq!(
        crate::chat_log::read_session_meta_full(&key)
            .unwrap()
            .home_type,
        None,
        "存量绝不写类型段（拍板 4 + 新①存量标记判据）"
    );
    assert!(flat.is_file(), "存量文件原地不动");
    let _ = std::fs::remove_file(&flat);
}

/// 不分配档臂：legacy / subagent / workflow 节点 / eval 岛键恒 None——
/// 永不进树、永不落锚（键形唯一化，防同进程其他用例的共享键 meta 干扰）。
#[test]
fn test_get_or_create_unassigned_kinds_return_none() {
    let u = uuid::Uuid::new_v4().simple().to_string();
    // legacy 键：尾段 `session:legacy` 精确匹配（x 段唯一化防碰撞）。
    let legacy = format!("agent:{u}:session:legacy");
    assert_eq!(get_or_create_session_home(&legacy), None, "{legacy}");
    for key in [
        format!("subagent:{u}"),
        format!("agent:main:subagent:{u}"),
        format!("workflow:wf-{u}"),
        format!("eval:{u}"),
    ] {
        assert_eq!(get_or_create_session_home(&key), None, "{key}");
        assert!(resolve_home_agent_id(&key).is_none(), "{key} 不落锚");
    }
}

/// 看板项目键臂（2026-12-01 看板项目会话化改造批次 1）：`board:project:{pid}`
/// get-or-create = 树内 `agents/board/{uuid}/home` + meta 类型段 `board`
/// 写齐 + 目录物化 + 幂等。分类器 `"board"` 前缀既有映射——本测钉「键构造
/// 单一真相源（nemesis-path）→ 分类器 → 物化」全链零分叉。
#[test]
fn test_get_or_create_board_project_key_shapes_into_board_tree() {
    let key = nemesis_path::session_kind::board_project_session_key(42);
    let home = get_or_create_session_home(&key).expect("board 项目键是分配档，必须进树");
    let id = resolve_home_agent_id(&key).expect("锚已绑");
    let rel = std::path::PathBuf::from("agents")
        .join("board")
        .join(&id)
        .join("home");
    assert!(
        home.ends_with(&rel),
        "树内 home 形态 = agents/board/{{uuid}}/home: {}",
        home.display()
    );
    assert_eq!(
        crate::chat_log::read_session_meta_full(&key)
            .unwrap()
            .home_type
            .as_deref(),
        Some("board"),
        "meta 类型段 = board（TTL 第三闸与 dashboard 树臂的路由锚）"
    );
    assert!(home.is_dir(), "get-or-create 即物化");
    assert_eq!(
        get_or_create_session_home(&key),
        Some(home),
        "幂等二调同路径"
    );
}
