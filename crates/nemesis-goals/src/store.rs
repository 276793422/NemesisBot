//! Goals 存取层（注册表 + goal.md + evals.jsonl）。
//!
//! 容错语义（nemesis-loop 同族）：坏文件 load 时 Err 透传（调用方诚实
//! 处理）；evals.jsonl 单行损坏跳过不炸台账。注册表写入走 [`update_registry`]
//! ——进程级互斥锁内 load-modify-save（WSAPI 人操作与评估闸引擎并发写
//! 同一文件的串行点），落盘走 [`nemesis_utils::write_file_atomic`] 统一
//! 原子写（BUG-20261118-152）。

use crate::state::{EvalRecord, GoalEntry};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// goals 目录名（`<workspace>/goals`，目标内容 + 评估台账落此）。
pub const GOALS_DIR_NAME: &str = "goals";
/// 注册表文件（`<workspace>/config/goals.json`）。
pub const GOALS_REGISTRY_FILE: &str = "goals.json";

/// 进程级注册表单写者锁。静态全局而非 per-workspace——临界区只有毫秒级
/// 文件读写，跨 workspace 串行无害；换来消费方零接线成本（不会漏锁）。
static REGISTRY_LOCK: Mutex<()> = Mutex::new(());

pub fn goals_dir(workspace: &Path) -> PathBuf {
    workspace.join(GOALS_DIR_NAME)
}

pub fn registry_path(workspace: &Path) -> PathBuf {
    workspace.join("config").join(GOALS_REGISTRY_FILE)
}

fn goal_md_path_in(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.goal.md"))
}

/// goal.md 落盘路径（`goals/{id}.goal.md`）。
pub fn goal_md_path(workspace: &Path, id: &str) -> PathBuf {
    goal_md_path_in(&goals_dir(workspace), id)
}

fn evals_path_in(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.evals.jsonl"))
}

fn evals_path(workspace: &Path, id: &str) -> PathBuf {
    evals_path_in(&goals_dir(workspace), id)
}

/// 原子写——委托全仓唯一权威 helper
/// [`nemesis_utils::write_file_atomic`]（BUG-20261118-152：此前自制
/// tmp+rename 用**固定临时名** `path.with_extension("tmp")`——并发写者
/// （多实例部署双 gateway 同 workspace / save_registry 直呼不持
/// REGISTRY_LOCK）在同名 tmp 上交错，先完成者的 rename 可把另一方写到
/// 一半的半截 JSON 提交成正式文件（坏账本顶掉好账本）。统一 helper 的
/// pid+序数+nanos 唯一临时名 + create_new + sync_all 先于 rename +
/// 失败清理结构性消除该家族（BUG-20261106-001 / BUG-20261109-024 同族
/// 收敛先例；Windows 目标被占 rename 失败由调用方诚实上报，不再自研
/// 重试）。unix 0o644（workspace 资产非凭据）。
fn atomic_write(path: &Path, body: &str) -> Result<(), String> {
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), body.as_bytes(), 0o644)
}

/// 读注册表（文件不存在 = 空表；损坏 = Err 透传诚实报错）。
pub fn load_registry(workspace: &Path) -> Result<Vec<GoalEntry>, String> {
    let path = registry_path(workspace);
    if !path.exists() {
        return Ok(Vec::new());
    }
    // BUG-20261120-025 横向同族收口：走 read_config_string 剥前导 UTF-8 BOM
    // （记事本保存形态）——registry.json 是用户可手编持久化面，裸
    // read_to_string 的 BOM 前缀会让 serde_json 报 expected value →
    // goals 列表全灭（错误引导用户删文件 = 丢注册表）。
    let body = nemesis_utils::fsutil::read_config_string(&path)
        .map_err(|e| format!("read registry failed: {e}"))?;
    serde_json::from_str(&body).map_err(|e| format!("parse registry failed: {e}"))
}

/// 写注册表（整表覆盖；调用方通常走 [`update_registry`] 而非直写）。
pub fn save_registry(workspace: &Path, entries: &[GoalEntry]) -> Result<(), String> {
    let body =
        serde_json::to_string_pretty(entries).map_err(|e| format!("serialize failed: {e}"))?;
    atomic_write(&registry_path(workspace), &body)
}

/// 注册表读-改-写（进程级互斥 + 原子落盘）。`f` 返回 Err 时整表放弃不落盘。
pub fn update_registry<R>(
    workspace: &Path,
    f: impl FnOnce(&mut Vec<GoalEntry>) -> Result<R, String>,
) -> Result<R, String> {
    let _guard = REGISTRY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = load_registry(workspace)?;
    let out = f(&mut entries)?;
    save_registry(workspace, &entries)?;
    Ok(out)
}

/// goal.md 写入（评估的单一真相源；人建/agent 自建同落此）。
pub fn write_goal_md(workspace: &Path, id: &str, content: &str) -> Result<(), String> {
    atomic_write(&goal_md_path(workspace, id), content)
}

/// goal.md 读取（None = 文件缺失——注册表在而目标文件被手删 = 诚实缺料）。
pub fn read_goal_md(workspace: &Path, id: &str) -> Result<Option<String>, String> {
    let path = goal_md_path(workspace, id);
    if !path.exists() {
        return Ok(None);
    }
    std::fs::read_to_string(&path)
        .map(|s| Some(nemesis_utils::fsutil::strip_bom(&s).to_string()))
        .map_err(|e| format!("read goal.md failed: {e}"))
}

/// 追加一条评估记录（jsonl 逐行；文件不存在即建）。
///
/// BUG-20261217-005：注册表在场检查（**持锁**覆盖检查+追加全程，与
/// remove_goal 的注册表阶段同锁串行，闭合 TOCTOU）——goal 在评估窗口
/// 内（含 3 次重试的分钟级 LLM 时长）被人 delete 后，迟到的评估留痕
/// 不得复活台账文件（remove_goal 三清已删 evals.jsonl，盲 append 重建
/// 孤儿文件；Dashboard evals 查询有在场检查不会展示它，盘上残留只误导
/// 审计）。不在场 = Err（调用方 warn 不炸）。
pub fn append_eval(workspace: &Path, id: &str, rec: &EvalRecord) -> Result<(), String> {
    let _guard = REGISTRY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !load_registry(workspace)?.iter().any(|e| e.id == id) {
        return Err(format!(
            "goal {id} not in registry (deleted during eval window?), eval record dropped"
        ));
    }
    let dir = goals_dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create goals dir failed: {e}"))?;
    let line = serde_json::to_string(rec).map_err(|e| format!("serialize failed: {e}"))?;
    // 撕裂尾修复（BUG-20261222-006）：append 前补齐无换行尾巴不粘连；句柄
    // read+append 并申请（append 句柄 Windows 无读权限）。
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .open(evals_path_in(&dir, id))
        .map_err(|e| format!("open evals failed: {e}"))?;
    let _ = nemesis_utils::file::repair_torn_tail(&mut f);
    writeln!(f, "{line}").map_err(|e| format!("append eval failed: {e}"))
}

/// 读评估台账尾部最近 `n` 条（原序旧→新；单行损坏 warn + 跳过）。
///
/// 读失败分型（BUG-20261223-039）：NotFound = 尚无评估静默返回空，其他
/// 读失败 warn 留线索后按空表返回。
pub fn read_evals_tail(workspace: &Path, id: &str, n: usize) -> Vec<EvalRecord> {
    let mut out = Vec::new();
    let path = evals_path(workspace, id);
    let raw = match std::fs::read(&path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
        Err(e) => {
            tracing::warn!(
                "[Goals] 读评估台账失败（{}）: {e}——按空台账处理",
                path.display()
            );
            return out;
        }
    };
    // 逐行解码（BUG-20261222-006）：撕裂尾劈中多字节字符只损失该行，
    // 不整文件读失败静默空（评估台账是 goal gate 的决策依据）。
    let (mut lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
    // 同族收口（BUG-20261120-025）：剥 BOM——jsonl 首行带 BOM 会被逐行解析
    // 误判损坏静默跳过，丢第一条评估记录。
    if let Some(first) = lines.first_mut() {
        *first = nemesis_utils::fsutil::strip_bom(first).to_string();
    }
    for line in &lines {
        match serde_json::from_str::<EvalRecord>(line) {
            Ok(rec) => out.push(rec),
            Err(e) => tracing::warn!("[Goals] skip corrupt eval line ({e})"),
        }
    }
    let start = out.len().saturating_sub(n);
    out.split_off(start)
}

/// 分配下一个 id（扫描 `G<n>.*` 文件**与注册表条目**取 max+1；id 单调
/// 不复用——done 后新建仍前进，台账/审计不留歧义）。并入注册表：手删
/// 文件/部分恢复造成的文件-注册表错位下，不与残留条目撞 id（撞 id 会让
/// 按 id 查找的更新/删除命中错行）。在 `update_registry` 闭包内调用安全：
/// `load_registry` 不取 `REGISTRY_LOCK`，无重入。
/// BUG-20261205-051：Result 化——`max+1` 在注册表条目/手放文件 id 为
/// `G<u64::MAX>` 时 debug panic / release 回绕 `G0`（后续创建与 find-by-id
/// 撞错行）；目录读失败（非 NotFound）与注册表损坏不再静默跳过（id 集
/// 未知时冒险分配可能撞号），一律诚实 Err。
pub fn alloc_id(workspace: &Path) -> Result<String, String> {
    let mut max = 0u64;
    // 目录未建（NotFound）= 文件源贡献 0，继续并扫注册表源（双源缺一不可
    // ——注册表有残留条目而目录被手删的错位态正是本函数要防的撞 id 面）。
    let entries = match std::fs::read_dir(goals_dir(workspace)) {
        Ok(e) => Some(e),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // BUG-20261206-087：错误必须带目录现场（此前裸 io 错误无路径，
        // 占位文件/权限问题无法从日志定位到 goals 目录）。
        Err(e) => {
            return Err(format!(
                "扫描 goals 目录 {} 失败: {e}",
                goals_dir(workspace).display()
            ))
        }
    };
    if let Some(entries) = entries {
        max = max_goal_id_in(entries, &goals_dir(workspace))?;
    }
    let registry = load_registry(workspace)?;
    for e in registry {
        let Some(n) = e.id.strip_prefix('G').and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        max = max.max(n);
    }
    max.checked_add(1)
        .map(|n| format!("G{n}"))
        .ok_or_else(|| "goal id 空间已耗尽（u64::MAX 已在用），无法分配新 id".to_string())
}

/// [`alloc_id`] 文件源的条目流核（条目流可注入，单测钉截断形态）。
/// BUG-20261223-040：逐项枚举错误 = 文件源 id 集未知，与目录读失败同口径
/// 诚实 Err——吞掉则截断清单的 max 偏小，分配到残留 goal.md 的 id。
pub(crate) fn max_goal_id_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    dir: &Path,
) -> Result<u64, String> {
    let mut max = 0u64;
    for e in entries {
        let e = e.map_err(|e| format!("扫描 goals 目录 {} 中断: {e}", dir.display()))?;
        let name = e.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_prefix('G') else {
            continue;
        };
        let Some(num) = stem.split(['.', '_']).next() else {
            continue;
        };
        if let Ok(n) = num.parse::<u64>() {
            max = max.max(n);
        }
    }
    Ok(max)
}

/// 删除 goal 三清：goal.md + evals.jsonl + 注册表行。文件已被手删时幂等
/// 跳过（best-effort）；注册表行不存在 = Err（调用方先校验在场）。
pub fn remove_goal(workspace: &Path, id: &str) -> Result<(), String> {
    let dir = goals_dir(workspace);
    update_registry(workspace, |entries| {
        let before = entries.len();
        entries.retain(|e| e.id != id);
        if entries.len() == before {
            return Err(format!("goal {id} not found in registry"));
        }
        Ok(())
    })?;
    for path in [goal_md_path_in(&dir, id), evals_path_in(&dir, id)] {
        if path.exists() {
            // BUG-20261123-018：清理类删除走韧性版（AV/索引器瞬时句柄
            // Windows 常态；单发失败 = 注册表已删但文件残留成永久孤儿），
            // 重试耗尽 WARN 留痕，NotFound 视为成功。
            if !nemesis_utils::fsutil::remove_file_resilient(&path) {
                tracing::warn!("[Goals] remove {} failed after retries", path.display());
            }
        }
    }
    Ok(())
}
