//! 原生插件事件文件桥（通用面——宿主零插件专属代码）。
//!
//! 任何已装载原生插件在其数据目录（`<workspace>/plugins/<name>/`，根或
//! 一级子目录）写 `events.jsonl`（追加式 JSON 行：
//! `{seq, ts_ms, type, target_id?, payload}`）即被桥接：
//!
//! - 逐行 → [`crate::native_plugin_loader::emit_event`]（插件独立
//!   EventHub，`GET /api/plugins/{name}/events/stream` 实时可见）；
//! - 同时 tracing 转发（target=`native_plugin`；失败类——type 含
//!   `failed`/`error`——升 WARN，其余 INFO；经 SSE 日志桥进宿主 Logs 面
//!   即「通知通道」）。
//!
//! 轮询纪律（2s std 线程，gateway 进程生命周期 daemon）：
//! - **字节偏移游标**——事件文件轮转/换代后 seq 从头计数，seq 水位不可
//!   作续读锚点；文件收缩（轮转 truncate/replace）或消失 → 游标重置；
//! - **启动只 tail 新行**——首见文件游标 = 现文件尾，不回放旧事件
//!   （台账视图是结构化回查面，事件流只做实时）；
//! - **半行不吞**——游标停在最后一条完整行的行尾，残行下轮补读；
//! - 候选面 = 数据目录根 + 一级子目录（`events.jsonl` / `*/events.jsonl`，
//!   read_dir 结果显式排序——目录序是平台实现细节）。
//!
//! 桥只读不删——事件文件的轮转/TTL 归插件自己管（单一写入方纪律）。

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// 单事件文件游标：最后一条已消费完整行的字节偏移。
type CursorMap = HashMap<PathBuf, u64>;

/// 桥接产物（测试缝——线程循环消费同型）。
#[derive(Debug, Clone, PartialEq)]
pub struct ForwardedEvent {
    pub plugin: String,
    pub event_type: String,
    /// 整行 JSON（seq/ts_ms/target_id/payload 全保留——UI 侧全量可见）。
    pub data: serde_json::Value,
    /// 失败类（type 含 failed/error）→ tracing WARN。
    pub warn: bool,
}

/// 收集一个已装载插件数据目录的候选事件文件（根 + 一级子目录；升序）。
fn candidate_event_files(data_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let root = data_dir.join("events.jsonl");
    if root.is_file() {
        out.push(root);
    }
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return out;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    // 目录序是平台实现细节（NTFS 字典序 vs ext4 哈希序）——显式排序。
    subdirs.sort();
    for d in subdirs {
        let f = d.join("events.jsonl");
        if f.is_file() {
            out.push(f);
        }
    }
    out.sort();
    out
}

/// 读取 [cursor..len) 区间并按完整行切块；返回 (行列表, 新游标)。
/// 新游标停在最后一条完整行行尾——残行留给下轮（半行不吞）。
fn read_complete_lines(path: &Path, cursor: &mut u64) -> Vec<String> {
    let Ok(mut f) = std::fs::File::open(path) else {
        // 消失 → 游标重置（下轮重现按首见处理）。
        *cursor = 0;
        return Vec::new();
    };
    let len = match f.metadata() {
        Ok(m) => m.len(),
        Err(_) => {
            *cursor = 0;
            return Vec::new();
        }
    };
    if len < *cursor {
        // 收缩（轮转 replace/truncate）→ 游标重置，按首见语义：本轮从 0
        // 读到现尾「只 tail 新行」？——重置后首读即回放新文件全量。轮转
        // 语义下新文件内容本就是「换代后的新事件」，回放一代内的当前文件
        // 是正确行为（events.1.jsonl 旧代不回看）。
        *cursor = 0;
    }
    if len <= *cursor {
        return Vec::new();
    }
    if f.seek(SeekFrom::Start(*cursor)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity((len - *cursor).min(1 << 20) as usize);
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let consumed = match text.rfind('\n') {
        // 全部完整行（含行尾换行）——游标推进到这段字节末尾。
        Some(pos) => pos + 1,
        // 无完整行——游标不动，整段留给下轮。
        None => 0,
    };
    *cursor += consumed as u64;
    text[..consumed]
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect()
}

/// 对一个已装载插件做一轮 tail：返回本轮桥接产物（首见文件只 tail 新行）。
fn poll_plugin(plugin: &str, data_dir: &Path, cursors: &mut CursorMap) -> Vec<ForwardedEvent> {
    let mut out = Vec::new();
    for file in candidate_event_files(data_dir) {
        let cursor = cursors.entry(file.clone()).or_insert_with(|| {
            // 首见：游标 = 现文件尾（只 tail 新行，不回放旧事件）。
            std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0)
        });
        for line in read_complete_lines(&file, cursor) {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                tracing::debug!(
                    target: "native_plugin",
                    plugin,
                    "[event bridge] 非 JSON 行跳过（{}）", file.display()
                );
                continue;
            };
            let event_type = v
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            if event_type.is_empty() {
                tracing::debug!(
                    target: "native_plugin",
                    plugin,
                    "[event bridge] 缺 type 字段跳过（{}）", file.display()
                );
                continue;
            }
            let warn = event_type.contains("failed") || event_type.contains("error");
            out.push(ForwardedEvent {
                plugin: plugin.to_string(),
                event_type,
                data: v,
                warn,
            });
        }
    }
    out
}

/// 桥线程主循环（gateway 进程生命周期 daemon）：每轮重新取已装载清单
/// （动态接住后装插件），逐插件 tail 数据目录。
fn bridge_loop(workspace: PathBuf) {
    let mut cursors: CursorMap = HashMap::new();
    loop {
        for p in crate::native_plugin_loader::list_loaded() {
            let data_dir = workspace.join("plugins").join(&p.name);
            if !data_dir.is_dir() {
                continue;
            }
            for ev in poll_plugin(&p.name, &data_dir, &mut cursors) {
                let level_line = format!(
                    "[NativePlugin][event] {} {} {}",
                    ev.plugin, ev.event_type, ev.data
                );
                if ev.warn {
                    tracing::warn!(target: "native_plugin", "{level_line}");
                } else {
                    tracing::info!(target: "native_plugin", "{level_line}");
                }
                crate::native_plugin_loader::emit_event(&ev.plugin, &ev.event_type, ev.data);
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// gateway 装配期启动桥线程（daemon——gateway 退出随进程收，无 join 面）。
pub fn spawn(workspace: PathBuf) {
    let builder = std::thread::Builder::new().name("native-plugin-event-bridge".to_string());
    match builder.spawn(move || bridge_loop(workspace)) {
        Ok(_) => tracing::info!(
            "[Gateway] 原生插件事件文件桥已启动（2s 轮询 tail；通用面——任何插件写 events.jsonl 即被桥接）"
        ),
        Err(e) => tracing::warn!(
            "[Gateway] 原生插件事件文件桥启动失败（非致命——插件事件流降级为台账回查面）: {e}"
        ),
    }
}

#[cfg(test)]
mod tests;
