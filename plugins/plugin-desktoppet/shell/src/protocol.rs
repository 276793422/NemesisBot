//! 行协议退役后的宿主桥应答分类与状态解析（B3）。
//!
//! 壳侧对桌宠的一切查询/指令都经宿主桥（host_bridge）→ 统一通道反连 → pet
//! ws_link 下行；监督线程与工具共用这一条路。本模块只剩两端共用的 wire 契约
//! 残留物：
//! - [`Reply`]：一次请求的四态分类（答 / 引擎挂起 / 拒绝 / 不可达）；
//! - [`PetInfo`] + [`parse_state`]：从 state 应答帧抠出桌宠身份（pid/managed/版本）；
//! - 常量 [`STATE_LINE`]（状态查询指令行）与 [`MAX_LINE_BYTES`]（出站行长度闸）。
//!
//! 历史形态（本机 TCP 行协议、端口文件握手、SupervisorConn 状态/事件连接）已
//! 随统一通道反连改造整体退役；pet 侧 wire 形态见 ../pet/INTEGRATION.md。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 单行字节上限（与桌宠侧 wire 契约同值；壳侧用它做指令出站长度闸）
pub const MAX_LINE_BYTES: usize = 1_000_000;

/// 状态请求行：桌宠用一行 `{"ok":true,"state":{…}}` 应答（pid/managed/version）
pub const STATE_LINE: &str = r#"{"action":"state"}"#;

/// 桌宠侧超时帧的错误码（引擎 2 秒没处理完；指令已入队，恢复后仍会执行）
pub const PET_ERR_TIMEOUT: &str = "timeout";

/// 一次请求的结果
#[derive(Debug)]
pub enum Reply {
    /// 桌宠应答了（`ok: true`）
    Ok(Value),
    /// 桌宠收到了，但引擎 2 秒内没处理完（锁屏 / 睡眠挂起）——指令已送达，
    /// 恢复后仍会执行（应答帧恒为 `{"ok":false,"err":"timeout"}`，不含
    /// 其他信息，故不带载荷）
    Timeout,
    /// 桌宠处理了并拒绝（`ok: false`）
    Err(Value),
    /// 链路不可达：桌宠没连上宿主 hub / 请求中途链路丢失
    Unreachable(String),
}

impl Reply {
    /// 从宿主桥带回的原始应答帧分类：`ok:true` → Ok；`err:"timeout"` 的拒绝帧
    /// → Timeout（引擎挂起语义）；其余 → Err
    pub(crate) fn from_frame(v: Value) -> Reply {
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Reply::Ok(v)
        } else if v.get("err").and_then(Value::as_str) == Some(PET_ERR_TIMEOUT) {
            Reply::Timeout
        } else {
            Reply::Err(v)
        }
    }
}

/// 桌宠的身份：`state` 应答里自报的子集（pid + 托管形态 + 版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PetInfo {
    pub pid: u32,
    /// 桌宠自报的托管形态（nemesisbot pet 形态 `pet_start` managed:true 置位）
    pub managed: bool,
    pub version: String,
}

/// 从 `{"ok":true,"state":{…}}` 里取桌宠身份（不是这个形态 = None）
pub fn parse_state(reply: &Value) -> Option<PetInfo> {
    let state = reply.get("state")?;
    let pid = state
        .get("pid")
        .and_then(Value::as_u64)
        .filter(|p| *p > 0)?;
    Some(PetInfo {
        pid: u32::try_from(pid).ok()?,
        managed: state
            .get("managed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        version: state
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

#[cfg(test)]
mod tests;
