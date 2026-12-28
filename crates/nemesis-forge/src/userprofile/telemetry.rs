//! WSAPI/UI 行为遥测（Forge 化重构批三，G6）。
//!
//! 此前 WSAPI 调用零持久化（ws_router 仅错误 warn、EventHub 1000 帧内存
//! 环形缓冲重启即丢）——「使用集群前先去诊断页点一遍」这类 UI 行为完全
//! 学不到。本模块在 router dispatch 点落盘调用流：`<ws>/logs/wsapi_usage.jsonl`
//! 每行 `{ts_ms, module, cmd, ok}`。
//!
//! 成本纪律：
//! - 全程 fire-and-forget（任何失败静默——遥测是学习侧旁路数据，绝不炸
//!   dispatch 主路径）；
//! - 同 (module, cmd, ok) 30s 窗口去重（Dashboard 2-3s 轮询压缩成 30s 一
//!   条；**ok 分键**——失败后 30s 内重试成功的「失败→成功」对两条都落，
//!   retry_candidates 挖掘器依赖该对子，8MB 上限 + 单代轮转 `.old`）；
//! - 写闸 = config `user_profile.ui_telemetry`（缺省 true；文本键控缓存
//!   BUG-20261229-006，配置翻开关不重启生效）。关 = 不落盘（隐私面：
//!   存储即闸，不止不挖掘）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// 同 (命令, 结果) 去重窗口（毫秒）。
const DEDUP_WINDOW_MS: i64 = 30_000;
/// 单文件轮转阈值（字节）。
const ROTATE_BYTES: u64 = 8 * 1024 * 1024;
/// 去重表容量上限（防 (module,cmd,ok) 组合无界增长）。
const DEDUP_CAP: usize = 512;

/// (module, cmd, ok) → 上次落盘 ts_ms（HashMap::new 非 const → LazyLock 包
/// 裹）。**ok 是键的一部分**（复查 2026-11-24）：按 (module,cmd) 去重会把
/// 「失败后 30s 内重试成功」的成功行吞掉，retry_candidates 恰恰依赖该
/// 失败→成功对；同结果轮询仍压缩为一条。
static DEDUP: std::sync::LazyLock<parking_lot::Mutex<HashMap<(String, String, bool), i64>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));
/// 写串行（多连接并发 dispatch 的 append 交错防线）。
static WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
/// config 开关门控缓存（复查 2026-11-25 分量化）：单槽存**两个开关分量**
/// ——总闸 `enabled` 与 UI 遥测 `ui_telemetry` 各取投影；若只缓存布尔
/// 结果，两个闸面（遥测 = 总闸∧ui / 信号 = 总闸）会互相覆盖单槽值。
/// BUG-20261229-006：缓存键从 mtime 等值改**已消费原始文本**（
/// BUG-20261104-359 / BUG-20261229-003 同族收编）——同刻改写 mtime 不
/// 前进漏检（346d3dc2/c584086a CI 实证形态），布尔翻转恰是等长改写无
/// len 闸可救；漏检方向 = 隐私写闸关不掉、学习总闸停不掉。
struct GateCache {
    path: PathBuf,
    /// 记账 = 消费：命中判据是盘上原始文本逐字节相等（剥 BOM 同源），
    /// 与任何时钟粒度无关。
    raw: String,
    enabled: bool,
    ui_telemetry: bool,
}
static GATE: parking_lot::Mutex<Option<GateCache>> = parking_lot::Mutex::new(None);
/// 轮转判定的累计近似计数（省 stat：每 256 次写 stat 一次）。
static WRITE_COUNT: AtomicU64 = AtomicU64::new(0);

/// dispatch 点遥测入口（web ws_router 调用；forge feature 闸在调用侧）。
///
/// `workspace`/`home` 任一缺失 = 跳过（workspace 定落盘路径、home 定
/// config 门控路径——Dashboard 链路两者齐备）。
pub fn record_wsapi_call(
    workspace: Option<&str>,
    home: Option<&str>,
    module: &str,
    cmd: &str,
    ok: bool,
) {
    let (Some(workspace), Some(home)) = (workspace, home) else {
        return;
    };
    if !telemetry_enabled(home) {
        return;
    }
    // 去重：同 (命令,结果) 30s 窗口一条（轮询压缩；真实重复点击 >30s 间隔
    // 照记；失败→成功对不被去重吞掉——ok 分键）。
    let now_ms = chrono::Utc::now().timestamp_millis();
    {
        let mut dedup = DEDUP.lock();
        let key = (module.to_string(), cmd.to_string(), ok);
        if let Some(last) = dedup.get(&key)
            && now_ms - *last < DEDUP_WINDOW_MS
        {
            return;
        }
        if dedup.len() >= DEDUP_CAP {
            dedup.clear(); // 简单防爆策略：清空重来（学习侧容忍）
        }
        dedup.insert(key, now_ms);
    }
    let line = serde_json::json!({
        "ts_ms": now_ms,
        "module": module,
        "cmd": cmd,
        "ok": ok,
    });
    let dir = Path::new(workspace).join("logs");
    let path = dir.join("wsapi_usage.jsonl");
    // 写路径串行 + fire-and-forget。
    let _w = WRITE_LOCK.lock();
    // 周期性轮转检查（每 256 次写 stat 一次，平时零 stat 成本）。
    if WRITE_COUNT
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(256)
    {
        rotate_if_oversized(&path);
    }
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    use std::io::Write;
    let _ = writeln!(f, "{line}");
}

/// config 开关分量读取（文本键控缓存：开关翻转不重启生效；config 缺席
/// = 全关，不落盘）。返回 `(总闸 enabled, UI 遥测 ui_telemetry)`。
fn gate_components(home: &str) -> (bool, bool) {
    let cfg_path = Path::new(home).join("config.json");
    // BUG-20261229-006：mtime 等值闸 → 文本键控（BUG-20261229-003 同款）。
    // 非 NotFound 读失败保留已缓存分量（读不到 ≠ 不存在，
    // BUG-20261229-002 纪律）；无缓存 fail-closed 全关。探测读与
    // load_config 内部读是两次读，中途改写由下一轮文本差异自愈收敛
    // （HotReloader 同款已判定界）。
    let raw = match nemesis_utils::fsutil::read_config_string(&cfg_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (false, false); // config 不存在 = 学习未配置，不落盘
        }
        Err(_) => {
            let gate = GATE.lock();
            return gate
                .as_ref()
                .filter(|c| c.path == cfg_path)
                .map(|c| (c.enabled, c.ui_telemetry))
                .unwrap_or((false, false));
        }
    };
    {
        let gate = GATE.lock();
        if let Some(c) = gate.as_ref()
            && c.path == cfg_path
            && c.raw == raw
        {
            return (c.enabled, c.ui_telemetry);
        }
    }
    let (enabled, ui) = nemesis_config::load_config(&cfg_path)
        .ok()
        .and_then(|cfg| cfg.user_profile)
        .map(|u| (u.enabled, u.ui_telemetry_enabled_or(true)))
        .unwrap_or((false, true));
    *GATE.lock() = Some(GateCache {
        path: cfg_path,
        raw,
        enabled,
        ui_telemetry: ui,
    });
    (enabled, ui)
}

/// 学习落盘**总闸**（复查 2026-11-25）：config `user_profile.enabled`。
/// 信号面（审批卡/estop，`collection::append_signal`）只认总闸——关闭
/// 状态下信号零消费者，落盘只积无消费数据（存储即隐私闸统一）。
pub fn profile_enabled(home: &str) -> bool {
    gate_components(home).0
}

/// UI 遥测闸 = 总闸 ∧ `user_profile.ui_telemetry`（wsapi_usage 面）。
fn telemetry_enabled(home: &str) -> bool {
    let (enabled, ui) = gate_components(home);
    enabled && ui
}

/// 超限轮转：`wsapi_usage.jsonl` → `wsapi_usage.jsonl.old`（单代，覆盖）。
pub(crate) fn rotate_if_oversized(path: &PathBuf) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() < ROTATE_BYTES {
        return;
    }
    let mut old = path.clone().into_os_string();
    old.push(".old");
    let _ = std::fs::rename(path, PathBuf::from(old));
}

#[cfg(test)]
mod tests;
