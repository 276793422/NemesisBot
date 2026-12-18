//! （2026-10-18 存储韧性三手法）：SQLite 打开面前置守卫——能力准入 /
//! schema 漂移对账 / 迁移前轮换备份 / WAL 降级。
//!
//! 供 nemesis-data（usage 账本）与 nemesis-board（board.db）同源消费
//! （feature `sqlite-preflight` 门控 rusqlite 依赖，未启用方零成本）。
//!
//! 动机（盘点，两高危存储的手法版加固）：
//! - `Connection::open` 对任意可读文件惰性成功——被覆盖/截断的垃圾文件
//!   要到第一条语句才炸，且报错面模糊；
//! - `user_version` 高于程序支持值的库（来自更新版本的程序）此前会被
//!   `set_version` 静默降级写回，迁移链跳过、运行期 "no such column"；
//! - 迁移链的 ALTER 无跨语句事务，进程中断会留半迁移库且无备份可回；
//! - `journal_mode = WAL` 在网络盘 / FAT / 只读句柄上失败会把整个启动
//!   炸掉（journal 模式回落 delete 完全可用，不应 fatal）。

use std::path::Path;

/// SQLite 3 文件头魔数（前 16 字节，`https://www.sqlite.org/fileformat2.html`）。
pub const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\x00";

/// 头部探测结果（`header_kind`）。
#[derive(Debug, PartialEq, Eq)]
pub enum HeaderKind {
    /// 文件不存在或 0 字节——SQLite 视作全新库，放行。
    New,
    /// 16 字节魔数命中——合法 SQLite 库，放行。
    Valid,
    /// 非 SQLite 内容（被其他程序覆盖 / 截断 / 编辑器存坏）。
    /// `head_hex` = 实际读到的前 ≤16 字节 hex 摘要（诊断用，不落内容）。
    Foreign { head_hex: String },
}

/// ① 能力准入：读文件头 16 字节判形态。
///
/// IO 错误（权限/被锁等）原样上抛，由调用方决定口径；`NotFound` 与
/// 0 字节文件归 [`HeaderKind::New`]（与 SQLite「空文件 = 合法新库」语义
/// 对齐，空文件也带不出魔数）。
pub fn header_kind(db_path: &Path) -> std::io::Result<HeaderKind> {
    use std::io::Read;

    let mut f = match std::fs::File::open(db_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HeaderKind::New),
        Err(e) => return Err(e),
    };
    if f.metadata()?.len() == 0 {
        return Ok(HeaderKind::New);
    }
    let mut head = [0u8; 16];
    let mut filled = 0usize;
    while filled < 16 {
        let n = f.read(&mut head[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    if filled == 16 && head == *SQLITE_HEADER {
        return Ok(HeaderKind::Valid);
    }
    Ok(HeaderKind::Foreign {
        head_hex: head[..filled].iter().map(|b| format!("{b:02x}")).collect(),
    })
}

/// Foreign 头的 loud 报错文案（带路径 + hex 摘要，便于定性是哪类坏文件）。
pub fn foreign_header_error(db_path: &Path, head_hex: &str) -> String {
    format!(
        "数据库文件不是 SQLite 格式，拒绝打开: {}（文件头 hex: {head_hex}；\
         可能已被其他程序覆盖、截断或写坏——如是误覆盖请从备份恢复，\
         如是磁盘满写坏请先清理磁盘）",
        db_path.display()
    )
}

/// ② schema 漂移对账：库的 `user_version` 高于本程序支持值 = 来自更新
/// 版本的程序，拒绝降级打开（旧版程序继续写会把新版 schema 当旧版
/// 处理，降级写回 version + 运行期 "no such column"）。
///
/// `current <= supported` 一律放行（含 0 = 全新库），真正的迁移链由
/// 调用方既有的 `if current < N` 顺序执行。
pub fn check_schema_drift(current: i32, supported: i32) -> Result<(), String> {
    if current > supported {
        return Err(format!(
            "数据库 schema 版本 {current} 高于本程序支持的 {supported}：\
             该库来自更新版本的程序，拒绝降级打开（请升级程序后再用，\
             或从 .bak 备份还原后让本版本重建）"
        ));
    }
    Ok(())
}

/// 迁移前轮换备份名：`board.db` → `board.db.bak.1` / `board.db.bak.2`。
fn backup_path(db_path: &Path, generation: u8) -> std::path::PathBuf {
    let mut s = db_path.as_os_str().to_os_string();
    s.push(format!(".bak.{generation}"));
    std::path::PathBuf::from(s)
}

/// ③ 迁移前轮换备份（`0 < current < SCHEMA_VERSION` 时由调用方触发；
/// 0 = 全新库无数据可保护）。
///
/// 流程：`wal_checkpoint(TRUNCATE)` 把 WAL 帧合并进主文件（best-effort，
/// 失败 warn 继续拷——纯拷主文件在 checkpoint 失败时可能少最新帧，但
/// 旧备份仍远好于无备份）→ 删 bak.2 → bak.1 改名 bak.2 → 拷当前库 →
/// bak.1（留 2 份）。所有备份步骤失败 = warn 不阻断迁移（保护措施
/// 失败不改变库本身的风险，但日志要响——评审可）。
pub fn backup_before_migrate(conn: &rusqlite::Connection, db_path: &Path, store_label: &str) {
    if let Err(e) = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
        tracing::warn!(store = store_label, error = %e, "迁移前 checkpoint 失败，备份可能不含最新 WAL 帧（继续备份）");
    }
    let bak2 = backup_path(db_path, 2);
    if let Err(e) = crate::fsutil::remove_file_retry(&bak2) {
        tracing::warn!(store = store_label, error = %e, "清理旧备份 bak.2 失败（继续轮换）");
    }
    let bak1 = backup_path(db_path, 1);
    // 轮换断了就不再覆盖 bak.1（保住旧一代备份，不双丢）。
    if bak1.exists()
        && let Err(e) = std::fs::rename(&bak1, &bak2)
    {
        tracing::warn!(store = store_label, error = %e, "备份轮换 bak.1→bak.2 失败，保留旧 bak.1 不覆盖（跳过本轮备份）");
        return;
    }
    match std::fs::copy(db_path, &bak1) {
        Ok(n) => tracing::info!(
            store = store_label,
            from = %db_path.display(),
            to = %bak1.display(),
            bytes = n,
            "迁移前备份完成（保留 2 份轮换）"
        ),
        Err(e) => tracing::warn!(
            store = store_label,
            error = %e,
            "迁移前备份失败（继续迁移，本轮无备份保护）"
        ),
    }
}

/// ④ WAL 降级：`journal_mode = WAL` 失败 warn 不崩——journal 模式回落
/// SQLite 默认（delete），功能不受损。
///
/// ⚠️ 不能用裸 `pragma_update`（BUG-20261124-020）：rusqlite 走
/// `execute_batch`，显式容忍 PRAGMA 返回行（ExecuteReturnedResults 分支
/// 被禁用，"Some PRAGMA may return rows"）；而 SQLite 对「无法激活 WAL」
/// 的形态——无共享内存支持的文件系统（网络盘/exFAT/FAT）、`:memory:` 库
/// ——的标准行为是**返回旧模式行**而非报错。Err 臂在这些形态上不可达，
/// 回落 delete 完全静默，模块动机场景（网络盘/FAT）恰好全部落空（只读
/// 连接/BUSY 才走 Err，既有测试恰好只钉了这两型）。改用
/// `pragma_update_and_check` 读回实际模式比对，非 wal 显式 warn——
/// 功能照旧回落可用，只补可观测性。
///
/// 与语义性 PRAGMA（`foreign_keys` / `busy_timeout`）刻意分离：那些
/// 保持调用方的硬闸（execute_batch 失败 = Err），journal 模式是性能
/// 优化不是语义。
pub fn set_wal_lenient(conn: &rusqlite::Connection, store_label: &str) {
    match conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0)) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {}
        Ok(mode) => tracing::warn!(
            store = store_label,
            actual_mode = %mode,
            "journal_mode=WAL 未被接受（实际 journal_mode={mode}，文件系统/库形态不支持共享内存），回落继续（功能不受损）"
        ),
        Err(e) => tracing::warn!(
            store = store_label,
            error = %e,
            "journal_mode=WAL 不可用（文件系统/句柄限制），回落默认 journal 模式继续（功能不受损）"
        ),
    }
}

/// ⑤ 原子迁移步（BUG-166，补齐模块动机第 4 条点名的洞）：单个
/// 版本步的全部语句 + `user_version` 版本戳在**同一事务**内原子落库。
///
/// 旧行为（裸 execute_batch：语句各自隐式提交；版本戳只在链末落一次）
/// 有两个毒化面：
/// ① 步内半途失败（磁盘满/崩溃/语句错误）→ 前面语句已提交，库处于半套
///    对象状态；下轮启动重跑本步 → "duplicate column name" 永久毒化
///    （只能靠手法③的备份人工恢复）；
/// ② 任意中段崩溃 → 版本戳未落 → 下轮从原版本重跑全链 → v1
///    "table already exists" 同样永久毒化。
/// 现在每步 `BEGIN IMMEDIATE;` → 事务内重读版本（并发先到者已推进则
/// 跳过）→ `{sql}; PRAGMA user_version={v};` → `COMMIT;`：
/// 失败 = 整体回滚且版本不动（下轮干净重试本步）；成功 = 库对象与版本戳
/// 同步前进（中段崩溃后下轮从断点续跑；SQLite DDL 可回滚）。
///
/// `label` 进错误信息（调用方带存储身份，如 "Board schema v5" /
/// "Schema v2"）。`schema_sql` 不得含显式事务语句（BEGIN/COMMIT）——
/// 由本函数统一包事务。
///
/// 返回 `Ok(true)` = 本步已执行；`Ok(false)` = 并发先到者已推进版本，
/// 本步跳过（BUG-20261211-008：拿锁后事务内重读 `user_version`，并发
/// 双开同一旧版库时后到者不得重复执行已提交步——否则 ALTER 步撞
/// "duplicate column name" 瞬态失败；busy_timeout 只保锁等待，不保
/// 语义幂等，与 taskstore migrate 的事务内重读同纪律）。返回 Err 时
/// 调用方无需清理：事务已回滚、版本戳未动，直接终止启动即可（下轮
/// 从断点重试）。
pub fn migrate_step(
    conn: &rusqlite::Connection,
    version: i32,
    label: &str,
    schema_sql: &str,
) -> Result<bool, String> {
    // BEGIN IMMEDIATE：拿写锁（并发首开下与先到者串行）。自身失败
    // （如 BUSY 超时）时事务未开，无需 ROLLBACK。
    conn.execute_batch("BEGIN IMMEDIATE;")
        .map_err(|e| format!("{label} migration begin failed: {e}"))?;
    // 拿锁后事务内重读版本：并发先到者可能已提交本步（BUG-20261211-008）。
    let cur: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| {
            let _ = conn.execute_batch("ROLLBACK;");
            format!("{label} migration re-read user_version failed: {e}")
        })?;
    if cur >= version {
        let _ = conn.execute_batch("COMMIT;");
        return Ok(false);
    }
    if let Err(e) = conn.execute_batch(&format!("{schema_sql}\nPRAGMA user_version = {version};")) {
        // execute_batch 首错即停，连接可能停在半开事务里——显式回滚把库
        // 还原到步前状态。
        let _ = conn.execute_batch("ROLLBACK;");
        return Err(format!("{label} migration failed: {e}"));
    }
    conn.execute_batch("COMMIT;").map_err(|e| {
        let _ = conn.execute_batch("ROLLBACK;");
        format!("{label} migration commit failed: {e}")
    })?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// 存储族装配门面（轻量版：接口化 + 漂移检测，
// 不引入第二引擎——`open_sqlite_store` 就是将来引擎分叉点，加引擎 = 新增
// 构造函数，调用方 spec 不变）。
// ---------------------------------------------------------------------------

/// 一步 schema 迁移（迁移链数组项；version 递增，门面按序跳过已应用步）。
pub struct Migration {
    pub version: i32,
    pub sql: &'static str,
    /// 迁移成功日志正文（门面拼 `[{label}] {log_note}` 板式）。
    pub log_note: &'static str,
}

/// 存储族描述——per-family open 装配的单一描述面。`StoreSpec` 是数据不是
/// trait（当前只有一族引擎实现，YAGNI；不做 trait 对象多态）。
pub struct StoreSpec {
    /// 日志/WAL 身份标签（带方括号，如 "[BoardStore]" / "[DataStore]"）。
    pub label: &'static str,
    /// 错误文案名词（"board database" / "database"）——既有测试逐字断言
    /// open/inspect 文案，门面拼 "Failed to inspect {noun} file: …" /
    /// "Failed to open {noun}: …"。
    pub db_noun: &'static str,
    /// 迁移步标签前缀（门面拼 "{prefix} v{version}"，如 "Board schema" /
    /// "Schema"——migrate_step 失败文案身份）。
    pub migrate_label: &'static str,
    /// 程序支持的 schema 版本（drift 对账基准 + 迁移终点）。
    pub schema_version: i32,
    /// 版本化迁移链（逐级前进，每步原子，手法⑤）。
    pub migrations: &'static [Migration],
}

/// 单一装配点：能力准入 → 打开 → WAL（lenient）→ 语义 PRAGMA（硬失败）→
/// drift 对账 → 迁移前轮换备份 → 迁移链 → 版本戳。行为与 board/db.rs、
/// data/db.rs 既有 open 序列等价（重构非重写）；差异经 `StoreSpec`
/// 携带：错误文案（`db_noun`）、WAL/日志标签（`label`）、迁移链与成功
/// 日志正文。
///
/// `foreign_keys = ON` 恒为语义闸；`extra_pragmas` 供调用方追加（board 的
/// `PRAGMA busy_timeout = 5000`，data 无）——门面自动补分号。
///
/// 目录创建（mkdir parents）留给调用方——两存储的错误文案
/// （"Failed to create board/data directory"）由既有测试逐字断言。
pub fn open_sqlite_store(
    db_path: &Path,
    spec: &StoreSpec,
    extra_pragmas: &[&str],
) -> Result<rusqlite::Connection, String> {
    // 防线（BUG-20261211-008）：迁移链数组与 schema_version 完整性断言。
    // 数组缺尾步时下方链末无条件版本戳会把 user_version 谎报到
    // schema_version——缺失步的 schema 变更永不执行且漂移对账永远放行，
    // 运行期 "no such column"（手法②注释点名的形态）。新增迁移版本漏
    // push 数组 = 这里 loud 拒绝，不静默跳步。
    if spec.schema_version > 0 {
        match spec.migrations.split_last() {
            None => {
                return Err(format!(
                    "{} spec invalid: schema_version={} 但迁移链为空（缺 v1 基线步）",
                    spec.label, spec.schema_version
                ));
            }
            Some((last, _)) if last.version != spec.schema_version => {
                return Err(format!(
                    "{} spec invalid: 迁移链尾步版本 {} ≠ schema_version {} \
                     （缺尾步迁移，链末版本戳会谎报已迁移）",
                    spec.label, last.version, spec.schema_version
                ));
            }
            Some(_) => {}
        }
    }

    // 手法① 能力准入：头 16 字节判定（垃圾文件 loud 拒绝，不等到首语句炸）。
    match header_kind(db_path)
        .map_err(|e| format!("Failed to inspect {} file: {e}", spec.db_noun))?
    {
        HeaderKind::New | HeaderKind::Valid => {}
        HeaderKind::Foreign { head_hex } => {
            return Err(foreign_header_error(db_path, &head_hex));
        }
    }

    let conn = rusqlite::Connection::open(db_path)
        .map_err(|e| format!("Failed to open {}: {e}", spec.db_noun))?;

    // 手法④ WAL 降级（lenient：网络盘/FAT/只读 warn 不崩，回落默认
    // journal）+ 语义 PRAGMA（硬失败）。
    set_wal_lenient(&conn, spec.label);
    let mut pragmas = String::from("PRAGMA foreign_keys = ON;");
    for p in extra_pragmas {
        pragmas.push_str(p);
        pragmas.push(';');
    }
    conn.execute_batch(&pragmas)
        .map_err(|e| format!("Failed to set pragmas: {e}"))?;

    let current_version: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap_or(0);

    // 手法② schema 漂移对账（拒绝降级打开）+ 手法③ 迁移前轮换备份
    // （全新库跳过；失败 warn 不阻断）。
    check_schema_drift(current_version, spec.schema_version)?;
    if current_version > 0 && current_version < spec.schema_version {
        backup_before_migrate(&conn, db_path, spec.label);
    }

    // 迁移链：逐级前进；每步原子 + 拿锁后重读幂等（migrate_step 手法⑤ +
    // BUG-20261211-008）；成功日志统一 `[{}] {}` 板式带 version 字段
    //（消息文本与既有两存储逐字一致；并发先到者已推进的步走 debug 留痕，
    // 不打「migrated」假事实）。
    for step in spec.migrations {
        if current_version < step.version {
            let label = format!("{} v{}", spec.migrate_label, step.version);
            let applied = migrate_step(&conn, step.version, &label, step.sql)?;
            if applied {
                tracing::info!(version = step.version, "[{}] {}", spec.label, step.log_note);
            } else {
                tracing::debug!(
                    version = step.version,
                    "[{}] 并发先到者已迁移本步，跳过（幂等重读命中）",
                    spec.label
                );
            }
        }
    }
    // 条件盖章（BUG-20261218-014）：链实际推进过（或全新库）才写版本号，
    // 已对齐库重开不再无条件重写页 1（脏 mtime + 无谓拿写锁）；
    // taskstore migrate() 同族先例见 BUG-20261212-048「同守卫的另一半」。
    if current_version != spec.schema_version {
        conn.pragma_update(None, "user_version", spec.schema_version)
            .map_err(|e| format!("Failed to set schema version: {e}"))?;
    }

    Ok(conn)
}

#[cfg(test)]
mod tests;
