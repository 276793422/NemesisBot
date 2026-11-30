//! v3 会话资源收敛（批次 6 UAT 适配）：bin runner 侧的双根会话文件解析。
//!
//! v3 定形后新会话的文件分居两处：
//! - 锚 meta 恒平面位：`logs/session_logs/{safe}.meta.json`（C16 路由锚，
//!   树成员定位依赖它——鸡生蛋锚点纪律）
//! - typed 会话树内：`agents/{类型}/{id}/home/session.json|chat_log.jsonl`
//!   （store json / chat log 的写侧定形落点）
//! - 存量/未定形会话平面旧位：`sessions/{safe}.json` |
//!   `logs/session_logs/{safe}.jsonl`
//!
//! 断言读取一律走 [`resolve_dual_root`]（锚驱动树内优先，锚/树缺席回落
//! 平面旧位——与生产 `read_chat_log` lenient 双读同口径）。钉死平面路径
//! 的旧断言在 v3 下会把树内会话误判为「文件缺失」（假红）。

use serde_json::Value;
use std::path::{Path, PathBuf};

fn sanitize(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 锚 meta 里的树内 home 路径（`agents/{类型}/{id}/home`）。锚缺席 /
/// id 形态不受控（非 32 位小写 hex）/ 类型段不在八段白名单 = None
/// （调用方回落平面旧位）。与 `nemesis_path::is_controlled_home_id` +
/// `session_kind::is_valid_type_segment` 同源口径（bin runner 不依赖
/// crate，白名单在此对齐硬编码）。
fn anchored_home_in_workspace(workspace: &Path, session_key: &str) -> Option<PathBuf> {
    let safe = sanitize(session_key);
    let meta_path = workspace
        .join("logs")
        .join("session_logs")
        .join(format!("{safe}.meta.json"));
    let data = std::fs::read_to_string(meta_path).ok()?;
    let v: Value = serde_json::from_str(&data).ok()?;
    let id = v.get("home_agent_id")?.as_str()?;
    if !(id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))) {
        return None;
    }
    let t = v.get("home_type")?.as_str()?;
    if !matches!(
        t,
        "chat" | "project" | "im" | "cluster" | "board" | "workflow" | "acp" | "heartbeat"
    ) {
        return None;
    }
    Some(workspace.join("agents").join(t).join(id).join("home"))
}

/// 会话文件双根解析：树内文件存在（锚驱动定位）优先，否则回落 `fallback`
/// 平面旧位路径。**不检查 fallback 是否存在**（调用方读失败自会报）。
pub fn resolve_dual_root(
    workspace: &Path,
    session_key: &str,
    file_name: &str,
    fallback: PathBuf,
) -> PathBuf {
    if let Some(home) = anchored_home_in_workspace(workspace, session_key) {
        let tree = home.join(file_name);
        if tree.is_file() {
            return tree;
        }
    }
    fallback
}

/// 平面锚 meta 路径（锚恒平面位，C16——树内文件不可派生 meta 路径，
/// `with_extension` 在树内形态会指到不存在的 `home/chat_log.meta.json`）。
pub fn anchor_meta_path(workspace: &Path, session_key: &str) -> PathBuf {
    workspace
        .join("logs")
        .join("session_logs")
        .join(format!("{}.meta.json", sanitize(session_key)))
}
