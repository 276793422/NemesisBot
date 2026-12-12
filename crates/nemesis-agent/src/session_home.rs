//! 会话资产区（session home）解析 —— 单一解析点（2026-11-12）。
//!
//! 每会话可绑定一个专属资产区 `agents/<home_agent_id>/home/`（分配点 =
//! sessions.create / fork copy-on-fork），plans/uploads/images/memory_vector
//! 按会话解析落自己的 home。绑定真相源 = chat_log sidecar meta 的
//! `home_agent_id`；None = 未绑定（存量会话 lenient，资产落全局旧位置，
//! 行为零变化）。
//!
//! 解析无缓存：meta 是小 JSON 文件（单读 <1ms），消息处理每轮 2~4 次调用
//! 远非瓶颈；不缓存换「fork 写 meta 后立即生效」的零失效成本。消费方 =
//! uploads 预取（admission/run_loop）、generate_image、plans 放行目录、
//! memory 选域、hydrate 回退查找——全部经本模块，禁止各自读 meta。
//!
//! D22 MAX_PATH 样本（v3 批次 6）：树内最深尾段 =
//! `agents/heartbeat/{32hex}/home/llm/{26字符时间戳}_{3hex}_subagent/{N}.AI.Response.raw.json`
//! 共 122 字符（heartbeat=最长类型段，llm 轮目录含 subagent tag=最深产物）；
//! 典型 workspace 根全路径 ~163~173 字符，至 Windows 默认 MAX_PATH 260
//! 余量 ~90。workspace 根路径 < ~120 字符即安全（Rust std 不自动加 `\\?\`
//! 长路径前缀，exe 未启 longPathAware——保持 workspace 简短是唯一指引）。

use std::path::{Path, PathBuf};

use crate::chat_log;

/// 受控形态校验（BUG-20261112-116）：绑定 id 只接受分配点的生成形态——
/// uuid simple（32 位小写 hex）。meta 是 workspace 内文件（LLM 经
/// write_file 可触达），无校验的 id 直接拼 `<workspace>/agents/<id>/home`
/// 会把 meta 污染升级成路径越界：`..`/分隔符注入的 id 让 plans 写放行
/// 锚点（`plan_products_dir_for`）、uploads/images 落盘、memory 域全部
/// 同源越界——后三者是内部 fs 写路径不经 WorkspaceBoundary 兜底。
/// nemesis-path 侧「agent_id 必须是受控生成的 uuid」的调用方契约在本
/// 解析点落地为代码强制：形态不符 = None（lenient 降级，资产落全局旧
/// 位置）——与「未绑定」同路径，零新增失败面；后续 `assign_session_home`
/// 幂等分支走同一校验，污染值会被下次分配自然覆盖自愈。
/// pub（2026-11-28 v3 批次 0 → 批次 5）：chat_log 记录面根分派与 bot 侧
/// 孤儿 home 对账 CLI（session homes-audit）同源消费（单一校验真相源，
/// 不再各处复抄正则）。真相源上移（v3 批次 6）：形态校验落 nemesis-path
/// （路径段职责；锚驱动树枚举同源消费），本函数为委托薄包装（调用面
/// 不变）。
pub fn is_controlled_home_id(id: &str) -> bool {
    nemesis_path::is_controlled_home_id(id)
}

/// 会话绑定的资产区 agent id（None = 未绑定/会话不存在/meta 损坏/形态
/// 不受控）。meta 侧车经 path 单例定位，无需 workspace 参数。
pub fn resolve_home_agent_id(session_key: &str) -> Option<String> {
    chat_log::read_session_meta_full(session_key)
        .and_then(|m| m.home_agent_id)
        .filter(|id| !id.is_empty() && is_controlled_home_id(id))
}

/// 会话 home 路由锚全量（v3 批次 1 类型感知）：`(id, 类型段)`。类型段
/// None = 存量绑定（拍板 4：扁平 `agents/{id}/home` 永久保留）。
/// 白名单校验与 [`chat_log::resolve_session_record_root`] 同源。
/// pub(crate)（v3 批次 5）：chat_trash 整树回收站的删除/恢复模式判定
/// 与原位重算同源消费（C16 三元组真相源，不再复抄锚读取）。
pub(crate) fn resolve_home_anchor(session_key: &str) -> Option<(String, Option<String>)> {
    let meta = chat_log::read_session_meta_full(session_key)?;
    let id = meta
        .home_agent_id
        .filter(|id| !id.is_empty() && is_controlled_home_id(id))?;
    let t = meta
        .home_type
        .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t));
    Some((id, t))
}

/// 会话资产区 home 绝对路径。类型感知（批次 1）：meta 带 `home_type`
/// （v3 定形会话）→ `agents/{类型}/{id}/home`；只带 id（存量绑定）→
/// 扁平 `agents/{id}/home`（拍板 4 原地）。未绑定 = None，调用方回落
/// 全局旧位置。全部资产消费方（uploads/images/plans/memory 域）经本单点
/// 自动跟随类型感知。
pub fn resolve_session_home(workspace: &Path, session_key: &str) -> Option<PathBuf> {
    let (id, t) = resolve_home_anchor(session_key)?;
    Some(nemesis_path::resolve_typed_agent_home_in_workspace(
        workspace,
        t.as_deref(),
        &id,
    ))
}

/// v3 批次 3（2026-11-28）：报文面根解析——**读侧零副作用**。
///
/// 会话 `llm/` 轮目录的归属解析：键可解析（有 home——typed 定形会话或
/// 存量绑定的扁平资产区）→ `Some(home/llm)`；未绑定 / 不分配档（subagent /
/// workflow 节点 / legacy）/ 锚非法 → `None`（调用方落 `logs/request_logs/
/// _no_session/` 安全网）。刻意走读侧（[`resolve_session_home`]）而非
/// `get_or_create_session_home`：观察者与前端直读面都不许为归因键凭空
/// 铸 home（board-review 归因到本机不存在的远端执行会话键时，写侧定形
/// 会造幻影树）。写位分配归集群 observer 的 B 端装配点（真实会话）。
pub fn resolve_llm_log_dir(workspace: &Path, session_key: &str) -> Option<PathBuf> {
    resolve_session_home(workspace, session_key).map(|home| home.join("llm"))
}

/// 存量项目会话资产树惰性迁移（2026-11-16 污染修复配套）。
///
/// 背景：修复前的分配点把项目会话的 `agents/<id>/home` 锚在**项目目录**
/// （用户的真实工作树）——修复后根恒主 workspace，但设备上已长出的旧树
/// 不会自己搬家。本函数把「主 workspace 树缺席 + meta 带 project_path +
/// 项目侧旧树在场」的会话整树搬回主 workspace。
///
/// 搬移策略：同卷 rename 优先（原子、瞬时）；失败（跨卷 / Windows 句柄
/// 占用）回落 copy + 韧性删——copy 臂先复核主侧目标仍缺席（并发窗口里
/// 另一调用者可能已完成迁移，此时放弃且**绝不清扫主侧**——那是赢家刚
/// 搬好的树）；copy 半残失败才清主侧残迹。搬后 best-effort 摘除项目侧
/// 空壳父目录（`remove_dir` 只删空目录，用户自己的 `agents/` 内容永不
/// 触碰）。幂等：主树已在 / 项目侧缺席 / meta 无项目路径 / 未绑定 =
/// no-op（稳态调用成本 = 一次 meta 读 + 一次 is_dir）。失败 = lenient
/// （WARN 不炸调用方——迁移失败会话降级为新空 home 继续用，旧树残留
/// 项目侧可人工搬）。
pub fn migrate_stale_project_session_home(workspace: &Path, session_key: &str) {
    let Some(id) = resolve_home_agent_id(session_key) else {
        return;
    };
    // 类型感知（批次 1）：主侧树位置随 meta.home_type（typed 会话主侧 =
    // v3 树内目录；存量绑定 = 扁平位）。项目侧旧树恒扁平公式（污染只
    // 发生在修复前的扁平形态）。
    // 扁平位显式走 typed(None)（2026-11-30 实体 home 收口：实体函数已
    // 改指 agents/agent/ 段，不再表达扁平语义——本函数两臂都是**会话**
    // 存量位，不能跟着实体收口漂移）。
    let main_home = resolve_session_home(workspace, session_key).unwrap_or_else(|| {
        nemesis_path::resolve_typed_agent_home_in_workspace(workspace, None, &id)
    });
    if main_home.is_dir() {
        return; // 已在正确位置（或已迁移过）
    }
    let Some(project_path) = chat_log::read_session_meta_full(session_key)
        .and_then(|m| m.project_path)
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
    else {
        return;
    };
    // 项目侧旧树恒扁平公式（污染只发生在修复前的扁平形态；typed(None)
    // 显式表达，2026-11-30 实体收口后实体函数不再指扁平位）。
    let legacy_home =
        nemesis_path::resolve_typed_agent_home_in_workspace(Path::new(&project_path), None, &id);
    if !legacy_home.is_dir() {
        return; // 项目侧无旧树（未受污染的会话 / project_path 已失效）
    }
    // 防呆：project_path == 主 workspace 时 legacy_home == main_home，
    // 上方 is_dir 已拦截，走不到这——不会出现「自己搬给自己」。
    if let Some(parent) = main_home.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!("[session_home] 迁移中止：父目录创建失败 {parent:?}: {e}");
        return;
    }
    // BUG-20261207-001：迁移重段守卫 offload——copy 臂韧性删除含睡眠退避，
    // async 调用方（chat_log 写链/WSAPI sessions.list/fork）直跑堵 worker。
    nemesis_utils::blocking::run_off_worker(|| {
        if std::fs::rename(&legacy_home, &main_home).is_err() {
            // rename 失败（跨卷 / 源树有打开句柄 / 并发竞争）。复核并发窗口：
            // 目标已在 = 另一调用者迁移完成，诚实放弃（不碰主侧）。
            if main_home.is_dir() {
                return;
            }
            if copy_dir_recursive(&legacy_home, &main_home).is_err() {
                // copy 半残：主侧目录必是本次 copy 臂所建（上方复核保证），
                // 清残迹避免半截树被误认为已迁移。
                let _ = nemesis_utils::fsutil::remove_dir_all_resilient(&main_home);
                tracing::warn!(
                    "[session_home] 存量资产树迁移失败（copy 臂），会话继续用新空 home: \
                 {legacy_home:?} → {main_home:?}"
                );
                return;
            }
            if !nemesis_utils::fsutil::remove_dir_all_resilient(&legacy_home) {
                tracing::warn!(
                    "[session_home] 迁移 copy 完成但项目侧旧树删除未净: {legacy_home:?}"
                );
            }
        }
        // 项目侧空壳摘除（best-effort，只删空目录；fsutil 韧性重试
        // BUG-20261210-028——迁移一次性位点无「下一拍」，瞬时句柄退避而非裸单发）。
        // `<project>/agents/<id>` → `<project>/agents` 两层都试——修复版 bug
        // 会话在项目目录留下完整 `agents/` 骨架，搬空后应归位。
        if let Some(shell) = legacy_home.parent() {
            nemesis_utils::fsutil::remove_dir_resilient(shell);
            if let Some(grand) = shell.parent() {
                nemesis_utils::fsutil::remove_dir_resilient(grand);
            }
        }
        tracing::info!("[session_home] 存量项目资产树已迁回主 workspace: {id}");
    });
}

/// 存量项目会话 todo 文件惰性迁移（2026-11-17 污染修复配套）。
///
/// 背景：2026-11-16 资产区修复漏网——todo 文件（bot 域会话态，锚
/// `{主 ws}/sessions/todo_{safe}.json`）的写侧（TodoToolConfig /
/// TodoCloseoutHook）此前被误判「合法项目根消费者」，项目会话的 todo 一直
/// 落 `{项目目录}/sessions/`；而删侧（回收站 / sessions 删除清空 /
/// logs_sweeper 孤儿清扫）全按主 workspace 寻址——删项目会话留孤儿文件在
/// 用户项目目录。修复后写侧改锚主 workspace，本函数把设备上已长出的旧
/// 文件搬回。
///
/// v3 批次 1 注记：本函数保持**平面公式寻址，不做定形感知分派**——它由
/// `assign_session_home_id` 在定形链内调用（此刻类型段未写，若经
/// `session_todo_write_path` 定形寻址会递归回 `ensure_record_shaping` 无限
/// 循环）。搬移目标恒为主侧平面位：typed 会话定形后 todowrite 全量提交落
/// `home/todo.json`（双读树内优先），平面位搬入的旧内容在下次全量提交后
/// 自然失活——todo 是模型态易失数据，可见性窗口损失可接受，不为此引入
/// 递归风险。
///
/// 搬移策略：同卷 rename 优先；失败（跨卷 / 句柄占用 / 并发）复核主侧
/// 目标仍缺席后 copy + 删源（单文件，无需递归）。**主侧已在 = 主侧胜**：
/// 修复后的写入恒落主侧，项目侧文件必是修复前旧态，best-effort 删除
/// （顺带清用户仓库里的污染残留；删除失败 WARN 不炸）。幂等：主侧已在
/// （无项目侧旧文件）/ 项目侧缺席 / meta 无项目路径 = no-op（稳态成本 =
/// 一次 meta 读 + 两次 exists）。失败 = lenient（WARN 不炸调用方——迁移
/// 失败会话降级为新空 todo 继续用，旧文件残留项目侧可人工搬）。
pub fn migrate_stale_project_session_todo(workspace: &Path, session_key: &str) {
    let Some(project_path) = chat_log::read_session_meta_full(session_key)
        .and_then(|m| m.project_path)
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
    else {
        return;
    };
    let main_todo = nemesis_path::session_todo_file_in_workspace(workspace, session_key);
    let legacy_todo =
        nemesis_path::session_todo_file_in_workspace(Path::new(&project_path), session_key);
    if main_todo.exists() {
        // 主侧已在（修复后写入落主侧）：项目侧若有旧文件必是修复前旧态，
        // 顺手清掉（用户仓库不容残留）；失败 WARN 留待人工。
        if legacy_todo.exists() {
            if let Err(e) = std::fs::remove_file(&legacy_todo) {
                tracing::warn!(
                    "[session_home] 项目侧旧 todo 清理失败（主侧已生效，不影响功能）: \
                     {legacy_todo:?}: {e}"
                );
            } else {
                remove_project_sessions_shell(&legacy_todo);
            }
        }
        return;
    }
    if !legacy_todo.exists() {
        return; // 项目侧无旧文件（未受污染的会话 / project_path 已失效 / 已迁移过）
    }
    // 防呆：project_path == 主 workspace 时 legacy_todo == main_todo，
    // 上方两个 exists 分支已拦截，走不到这——不会「自己删自己」。
    if let Some(parent) = main_todo.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!("[session_home] todo 迁移中止：父目录创建失败 {parent:?}: {e}");
        return;
    }
    if std::fs::rename(&legacy_todo, &main_todo).is_err() {
        // rename 失败：复核并发窗口（目标已在 = 另一调用者完成，诚实放弃）。
        if main_todo.exists() {
            return;
        }
        if std::fs::copy(&legacy_todo, &main_todo).is_err() {
            tracing::warn!(
                "[session_home] 存量 todo 迁移失败，会话降级为新空 todo 继续: \
                 {legacy_todo:?} → {main_todo:?}"
            );
            return;
        }
        if let Err(e) = std::fs::remove_file(&legacy_todo) {
            tracing::warn!(
                "[session_home] todo 迁移 copy 完成但项目侧旧文件删除未净: {legacy_todo:?}: {e}"
            );
        }
    }
    remove_project_sessions_shell(&legacy_todo);
    tracing::info!("[session_home] 存量项目 todo 已迁回主 workspace: {session_key}");
}

/// 项目侧空壳摘除（best-effort `remove_dir` 只删空目录）：todo 搬走后
/// `{project}/sessions/` 若已被搬空则归位；用户自己的内容永不触碰
/// （非空即败护栏原样；瞬时句柄走韧性退避 BUG-20261210-028——惰性迁移
/// 一次性位点无「下一拍重试」）。
fn remove_project_sessions_shell(legacy_todo: &Path) {
    if let Some(sessions_dir) = legacy_todo.parent() {
        nemesis_utils::fsutil::remove_dir_resilient(sessions_dir);
    }
}

/// fork 产物独立记忆域（2026-11-12 拍板「只在分叉时分叉」）：meta 有 fork
/// 血缘（`parent` 在场）且 home 已绑定 → `Some(<home>/memory/memory_vector)`
/// ——分支间与对父会话记忆隔离，域随 home 树存在；普通会话 / 未绑定 /
/// 无血缘 = None（维持现状：对话组 → 主域、项目组 → 项目 agent 域，行为
/// 零变化）。装配侧经 `MemoryToolExecutor::with_session_domain_resolver`
/// 注入，运行时按 session_key 懒构造。
///
/// v3 批次 4（新① 存量双轨 + ④ worker 归置）扩面：私有池家族从
/// 「fork 血缘」扩为三支——
/// - **fork 血缘**（不变）；
/// - **新建项目会话**（meta `home_type == "project"`）：会话私有池，与
///   存量项目会话（`home_type` 缺席 → None → 调用方回落项目 agent 镜像
///   域）双轨并存——存量维持镜像池行为零变化，新建落会话树内；
/// - **新建 cluster worker 会话**（meta `home_type == "cluster"`）：B 端
///   worker 的 memory 工具落会话私有池（④，随 v3 会话 home，与项目同
///   规则）——worker 侧 store 不再泄进本地用户全局池。
///
/// 对话族/IM 等其余类型段（含新建 chat 会话）恒 None → 全局池（验收
/// 线：普通会话全局池）。判据单一真相源 = meta（`home_type` 由批次 1/2
/// 分配点写齐；缺席 = 存量，双轨分流锚）。
pub fn resolve_session_memory_domain(workspace: &Path, session_key: &str) -> Option<PathBuf> {
    let meta = chat_log::read_session_meta_full(session_key)?;
    let fork_lineage = meta.parent.as_ref().is_some_and(|p| !p.trim().is_empty());
    let seg = meta.home_type.as_deref().unwrap_or("");
    let private_pool_family = fork_lineage
        || seg == nemesis_path::session_kind::PROJECT_TYPE_SEGMENT
        || seg
            == nemesis_path::session_kind::SessionKind::Cluster
                .type_segment()
                .unwrap_or_default();
    if !private_pool_family {
        return None;
    }
    let home = resolve_session_home(workspace, session_key)?;
    Some(home.join("memory").join("memory_vector"))
}

/// 为新会话分配资产区 id（uuid simple）+ 落 meta（**不物化目录**——
/// 物化由 [`assign_session_home`] 按 meta.home_type 类型感知执行；v3
/// 定形时序（批次 1）需要「先绑 id → 写类型段 → 再物化」三步分离，否则
/// 定形会先落一个空扁平目录再落树内目录，残留空壳）。幂等：已有绑定 =
/// 原样返回不覆盖（fork 已写 / 并发分配窗口的赢家优先），幂等分支顺带
/// 惰性迁移（2026-11-16/17：存量项目树与 todo 搬回主 workspace）。失败
/// （meta 写不进）= Err。
pub fn assign_session_home_id(workspace: &Path, session_key: &str) -> Result<String, String> {
    if let Some(existing) = resolve_home_agent_id(session_key) {
        // 幂等分支顺带惰性迁移（2026-11-16）：绑定在但主侧树缺席时，
        // 存量项目树搬回主 workspace——消息路径（admission/binding）与
        // create 重入都经这里，无需各自感知迁移。（2026-11-17 加）todo
        // 文件同族迁移——写侧改锚主 ws 后旧文件搬回，挂同一消息路径。
        migrate_stale_project_session_home(workspace, session_key);
        migrate_stale_project_session_todo(workspace, session_key);
        return Ok(existing);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    chat_log::write_session_home_agent(session_key, &id);
    // 写后回读校验（meta 写失败静默会产出「绑定假成功」——资产落全局而
    // 消费方按 home 解析，读空目录比落全局更糟）。
    match resolve_home_agent_id(session_key) {
        Some(v) if v == id => {}
        _ => {
            return Err(format!(
                "session home 绑定写入失败（meta 回读不符）: {session_key}"
            ));
        }
    }
    Ok(id)
}

/// 为新会话分配资产区 id + 类型感知物化 home 目录。幂等（绑定已在了
/// 就地物化）。目录位置随 meta.home_type：typed 会话 → v3 树内
/// `agents/{类型}/{id}/home`；存量绑定 → 扁平位（拍板 4）。返回生效的
/// id。失败（meta 写不进 / 目录建不了）= Err，调用方决定整体失败或
/// lenient（create 主流程建议 lenient——资产区是增量能力，不得绑架会话
/// 创建）。
pub fn assign_session_home(workspace: &Path, session_key: &str) -> Result<String, String> {
    let id = assign_session_home_id(workspace, session_key)?;
    // 物化（幂等 create_dir_all）：分配即物化——fork ghost 分支、消费方
    // 落盘、验收面都无需再特判「绑定在目录不在」。位置类型感知。
    let home = resolve_session_home(workspace, session_key)
        .ok_or_else(|| format!("session home 锚回读失败: {session_key}"))?;
    std::fs::create_dir_all(&home)
        .map_err(|e| format!("session home 目录创建失败（{home:?}）: {e}"))?;
    Ok(id)
}

/// v3 批次 2（A1 统一收口，2026-11-28）：全族分配统一入口——幂等
/// get-or-create。实现与 [`crate::chat_log::ensure_record_shaping`] 同源
/// （快路径直返 / 不分配档永不进树 / 存量平面原地保护 / SHAPING_LOCK 锁
/// 内重查 / 绑 id → 写类型段 → 类型感知物化 → 空扁平壳摘除）：分配档
/// 会话返回物化后的 `Some(home)`；存量平面（拍板 4 原地承诺）与不分配档
/// （legacy / subagent / workflow 节点 / eval 岛）返回 `None`（资产走全局
/// 旧位置，零行为变化）。
///
/// 与 [`assign_session_home`]（只绑 id、按 meta 现状物化——类型段缺席时
/// 物化扁平位）的差异：**类型段在分配点写齐**——新会话首次装配
/// （sessions.create / bindings / admission 惰性补分配）即定型进树，不再
/// 依赖首次 append 的内联定形兜底；早于首条记录落盘的资产（uploads 预取
/// 等）从此直接落树内 home，消除「扁平壳先接客 → 壳非空摘不掉 → 资产/
/// 记录跨根分裂」的窗口。内部失败已 lenient（定形 warn 留痕后回
/// GlobalFlat）——None 语义统一为「本次不进树，调用方走全局旧位置」。
pub fn get_or_create_session_home(session_key: &str) -> Option<PathBuf> {
    match chat_log::ensure_record_shaping(session_key) {
        crate::chat_log::RecordRoot::SessionHome(home) => Some(home),
        crate::chat_log::RecordRoot::GlobalFlat => None,
    }
}

/// 复制源会话资产区到新会话 home（fork copy-on-fork）。返回新会话 home id。
///
/// 契约（v3 批次 1 重构）：**新会话的 home 锚与树由 jsonl 首写定形建立**
/// （[`crate::session_fork::fork_session_opts`] 锚继承前置——typed 源的
/// 锚/类型段与项目绑定在 create 前已预写进 meta），本函数只负责**资产
/// 携带**：把源 home 的资产条目合并复制进新 home，记录集（chat_log.jsonl /
/// sidecar 家 / boundary / ledger / session.json / todo / wip / capture /
/// llm——[`crate::chat_log::home_files::RECORD_ENTRY_NAMES`]）一律排除。
/// 整树复制 + 锚改写的旧形态在 v3 布局下是双因事故：源的全量 chat_log.jsonl
/// 被复制进新 home 后，读侧树内优先命中复制副本，fork 切断行（定形树里
/// 的那份）被静默遮蔽，分支拿到的是未切断的源全量历史。
///
/// 源未绑定 = lenient no-op（返回 `Ok(None)`，新会话行为对齐源）。
/// 新会话锚缺席（边角：非分配档 fork / 直接调用本函数而未经 fork 主链）
/// = 诚实建立全新空 home（继承源类型段不继承资产——对齐旧「目录缺席」臂）。
/// 源目录缺席（绑定在树没了）= 无资产可带，fork 照常成立。
/// 复制失败 = Err（调用方按 fork 整体失败回退；本函数 best-effort 清扫
/// 整个新 home 树——此刻会话尚未向用户交付，树内只有定形 jsonl 与半份
/// 资产，endpoint 回退链 delete_session 摘 meta/store/jsonl，树由本函数
/// 清扫，不留孤儿）。
pub fn fork_copy_session_home(
    workspace: &Path,
    source_key: &str,
    new_key: &str,
) -> Result<Option<String>, String> {
    // 源会话可能还是存量项目树形态（升级后未经 sessions.list/消息路径
    // 触发迁移）——先迁移再解析，fork 复制才不会因「主侧缺席」把源资产
    // 误判成空 home。
    migrate_stale_project_session_home(workspace, source_key);
    migrate_stale_project_session_todo(workspace, source_key);
    let Some(src_home) = resolve_session_home(workspace, source_key) else {
        return Ok(None);
    };
    // 新会话锚以 jsonl 首写定形的裁决为准——不另铸 uuid、不改锚（改锚 =
    // 定形树成孤儿 + 切断 jsonl 被源全量副本遮蔽，见函数文档）。
    let Some(new_home) = resolve_session_home(workspace, new_key) else {
        // 新会话未定形（边角）：诚实建立全新空 home（继承源类型段）。
        let src_meta = chat_log::read_session_meta_full(source_key);
        let src_type = src_meta.as_ref().and_then(|m| {
            m.home_type
                .as_deref()
                .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t))
        });
        let id = assign_session_home_id(workspace, new_key)?;
        if let Some(t) = src_type {
            chat_log::write_session_home_type(new_key, t);
        }
        let dst = nemesis_path::resolve_typed_agent_home_in_workspace(workspace, src_type, &id);
        std::fs::create_dir_all(&dst)
            .map_err(|e| format!("session home 目录创建失败（{dst:?}）: {e}"))?;
        return Ok(Some(id));
    };
    let Some(new_id) = resolve_home_agent_id(new_key) else {
        // resolve_session_home 命中而 id 读不到 = 锚状态自相矛盾（meta 在
        // 两次读之间被摘除），按复制失败处理（回退链会摘掉半残会话）。
        cleanup_fork_dst(&new_home);
        return Err(format!("fork home：新会话锚回读失败: {new_key}"));
    };
    // 资产合并复制：逐条目排除记录集（symlink 跳过——防树逃逸）。
    let entries = match std::fs::read_dir(&src_home) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // 源绑定在但目录缺席（人工删除/迁移残留）= 无资产可带，
            // 新 home（定形已建）照常成立。
            return Ok(Some(new_id));
        }
        Err(e) => return Err(format!("home 复制：读源目录 {src_home:?} 失败: {e}")),
    };
    let mut names: Vec<std::ffi::OsString> = entries
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("home 复制：枚举源目录 {src_home:?} 失败: {e}"))?
        .into_iter()
        .map(|e| e.file_name())
        .collect();
    // 有序消费 read_dir（跨平台顺序是实现细节，排序让错误现场可复现）。
    names.sort();
    for name in names {
        if chat_log::home_files::is_record_entry_name(&name) {
            continue;
        }
        let from = src_home.join(&name);
        // symlink_metadata 对断链 symlink 也返回 Ok——file_type 判别即可；
        // 读不到元数据的条目按不可信跳过。
        if std::fs::symlink_metadata(&from)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            continue;
        }
        if let Err(e) = copy_dir_recursive(&from, &new_home.join(&name)) {
            cleanup_fork_dst(&new_home);
            return Err(e);
        }
    }
    Ok(Some(new_id))
}

/// fork 失败臂清扫：home 树韧性删除 + `agents/<id>/` 空壳父目录摘除。
/// create_dir_all(dst_home) 建了两层（父壳 + home），只删 home 层会留下
/// 空壳父目录（真场景压测实锚：独占锁打断复制后 `agents/<uuid>/` 滞留）。
/// 父壳摘除 = best-effort `remove_dir`（只删空目录）：非空（不该发生）
/// 诚实失败，瞬时句柄走韧性退避（BUG-20261210-028——fork 失败清扫一次性
/// 位点无「下一拍」）——空壳无绑定指向、sessions.list 不可见，残留无害。
fn cleanup_fork_dst(dst_home: &Path) {
    if !nemesis_utils::fsutil::remove_dir_all_resilient(dst_home) {
        tracing::warn!("[session_home] fork 失败后目标树清扫未净: {:?}", dst_home);
    }
    if let Some(parent) = dst_home.parent() {
        nemesis_utils::fsutil::remove_dir_resilient(parent);
    }
}

/// 递归复制目录树（文件 + 子目录，symlink 跳过——资产树内不应有且跨平台
/// 语义分裂）。错误带现场（源→目标路径），fork 回退方按 Err 处理。
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("home 复制：创建目标目录 {dst:?} 失败: {e}"))?;
    let entries = std::fs::read_dir(src)
        .map_err(|e| format!("home 复制：读源目录 {src:?} 失败: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("home 复制：枚举源目录 {src:?} 失败: {e}"))?;
    // 有序消费 read_dir（跨平台顺序是实现细节，遍历序不影响复制正确性，
    // 但排序让错误现场可复现）。
    let mut entries = entries;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let target = dst.join(&name);
        let meta = entry
            .file_type()
            .map_err(|e| format!("home 复制：读 {path:?} 类型失败: {e}"))?;
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)
                .map_err(|e| format!("home 复制：{path:?} → {target:?} 失败: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
