//! 监督决策的纯函数面：阶段枚举、时序参数、退避 / 熔断 / 存活判定、工具面
//! 裁决与配置写拦截。没有 IO、没有时钟——状态机的每一步判定都从这里出，
//! 测试直接钉死。

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 监督阶段（对外可见的状态；序列化为 snake_case，`np_status` 与工具回包共用）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// 正在拉起执行体、等端口握手
    Starting,
    /// 监督者事件连接在线
    Running,
    /// 丢了桌宠，退避后重拉
    Backoff,
    /// 插件已装载但不自动拉起（`auto_start` 关，缺省初相）：等人唤出，
    /// 或接管独立形态的桌宠
    Standby,
    /// 用户关闭了桌宠——不重拉，只等它自己回来或面板唤出
    UserStopped,
    /// 连续失败到上限，停止自动拉起
    GaveUp,
    /// 找不到桌宠执行体（nemesisbot.exe）
    ExecutorMissing,
    /// 执行体不支持 pet 形态（预检 `--pet-check` 没给出能力声明）
    ExecutorIncompatible,
    /// 当前会话没有可交互的桌面（服务会话 / 无可见窗口站）
    Unavailable,
    /// 插件已停机
    #[default]
    Stopped,
}

impl Phase {
    /// 全部阶段（测试遍历裁决表用；顺序与声明序一致）
    #[cfg(test)]
    pub const ALL: [Phase; 10] = [
        Phase::Starting,
        Phase::Running,
        Phase::Backoff,
        Phase::Standby,
        Phase::UserStopped,
        Phase::GaveUp,
        Phase::ExecutorMissing,
        Phase::ExecutorIncompatible,
        Phase::Unavailable,
        Phase::Stopped,
    ];

    /// 面向人的阶段名（日志 / 工具回包 / 面板共用）
    pub fn label(&self) -> &'static str {
        match self {
            Phase::Starting => "启动中",
            Phase::Running => "运行中",
            Phase::Backoff => "重启退避中",
            Phase::Standby => "待机（不自动拉起）",
            Phase::UserStopped => "已被用户关闭",
            Phase::GaveUp => "连续启动失败，已停止自动拉起",
            Phase::ExecutorMissing => "找不到桌宠执行体",
            Phase::ExecutorIncompatible => "桌宠执行体不支持托管形态",
            Phase::Unavailable => "当前会话没有可交互桌面",
            Phase::Stopped => "插件已停机",
        }
    }

    /// snake_case 序列化名的手写对照表——测试拿它钉死派生的
    /// `#[serde(rename_all = "snake_case")]`（生产序列化走派生，不走这里）
    #[cfg(test)]
    pub fn wire_name(&self) -> &'static str {
        match self {
            Phase::Starting => "starting",
            Phase::Running => "running",
            Phase::Backoff => "backoff",
            Phase::Standby => "standby",
            Phase::UserStopped => "user_stopped",
            Phase::GaveUp => "gave_up",
            Phase::ExecutorMissing => "executor_missing",
            Phase::ExecutorIncompatible => "executor_incompatible",
            Phase::Unavailable => "unavailable",
            Phase::Stopped => "stopped",
        }
    }

    /// 监督线程在这个阶段会不会自动拉起执行体
    pub fn auto_launches(&self) -> bool {
        matches!(
            self,
            Phase::Starting | Phase::Running | Phase::Backoff | Phase::ExecutorMissing
        )
    }
}

/// 监督时序参数（生产值见 [`Timing::default`]；测试注入缩小值）
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// TCP 连接超时
    pub connect_timeout: Duration,
    /// 拉起执行体后等端口握手的上限
    pub handshake_wait: Duration,
    /// 等端口握手期间的复查步长
    pub handshake_poll: Duration,
    /// 探测首行握手的应答等待
    pub probe_hello_timeout: Duration,
    /// 探测 state 请求的应答等待（桌宠服务线程对引擎 2 秒超时，留余量）
    pub probe_state_timeout: Duration,
    /// 工具请求的应答等待
    pub command_timeout: Duration,
    /// 事件连接单次读的等待（= 监督线程的 tick）
    pub event_tick: Duration,
    /// 事件连接保活间隔（桌宠侧 600 秒无数据即断开）
    pub keepalive_interval: Duration,
    /// 保活发出后等应答的上限，超了判连接半开
    pub keepalive_timeout: Duration,
    /// 桌宠挂起（握手成立、引擎不应答）时重读状态的间隔
    pub unresponsive_refresh: Duration,
    /// 丢失桌宠后等后继实例的窗口（崩溃兜底 3 秒后重拉，给足启动时间）
    pub successor_wait: Duration,
    /// 等后继 / 慢轮询的复查步长
    pub reprobe_step: Duration,
    /// 只接管不拉起的阶段（用户关闭 / 熔断 / 执行体缺席…）的复查间隔
    pub slow_poll: Duration,
    /// 用户关闭桌宠之后加密复查的窗口（用户自己重开、或另一个桌宠实例
    /// 接管了旧实例时尽快跟上，不必等满一个慢轮询）
    pub user_stop_watch: Duration,
    /// 预检 `--check` 的等待上限
    pub precheck_timeout: Duration,
    /// 停机时等监督线程退出的上限
    pub stop_wait: Duration,
    /// 急停时 auto_stop 的等待上限
    pub estop_stop_timeout: Duration,
    /// 工具请求撞上「启动中 / 退避中」时最多等多久。要盖得住一次完整的
    /// 拉起（预检 3 秒 + 等握手 10 秒 + 余量）——面板的唤出才等得到确定结局
    pub tool_start_wait: Duration,
    /// 退避阶梯的单位时长（第 n 次失败的退避 = [`backoff_secs`] × 本值；
    /// 生产 1 秒，测试注入毫秒级）
    pub backoff_unit: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_millis(500),
            handshake_wait: Duration::from_secs(10),
            handshake_poll: Duration::from_millis(200),
            probe_hello_timeout: Duration::from_secs(1),
            probe_state_timeout: Duration::from_secs(3),
            command_timeout: Duration::from_secs(3),
            event_tick: Duration::from_millis(200),
            keepalive_interval: Duration::from_secs(120),
            keepalive_timeout: Duration::from_secs(10),
            unresponsive_refresh: Duration::from_secs(15),
            successor_wait: Duration::from_secs(8),
            reprobe_step: Duration::from_millis(500),
            slow_poll: Duration::from_secs(5),
            user_stop_watch: Duration::from_secs(3),
            precheck_timeout: Duration::from_secs(3),
            stop_wait: Duration::from_secs(1),
            estop_stop_timeout: Duration::from_millis(2500),
            tool_start_wait: Duration::from_secs(15),
            backoff_unit: Duration::from_secs(1),
        }
    }
}

/// 退避阶梯（秒；第 n 次连续失败取第 n 档，超出取末档）
pub const BACKOFF_SECS: &[u64] = &[1, 2, 4, 8, 16, 30];

/// 连续失败这么多次就停止自动拉起——等人工唤出或桌宠自己回来
pub const GIVE_UP_AFTER: u32 = 3;

/// 一次在线时长不足这个值的运行算「早夭」（计一次失败）；跑满则失败计数清零
pub const STABLE_AFTER: Duration = Duration::from_secs(10);

/// 第 `consecutive_failures` 次失败后的退避时长（计数从 1 起；0 按 1 处理）
pub fn backoff_secs(consecutive_failures: u32) -> u64 {
    let idx = (consecutive_failures.max(1) - 1) as usize;
    BACKOFF_SECS[idx.min(BACKOFF_SECS.len() - 1)]
}

/// 失败计数是否到了熔断线
pub fn gives_up(consecutive_failures: u32) -> bool {
    consecutive_failures >= GIVE_UP_AFTER
}

/// 存活时长不足 [`STABLE_AFTER`] = 早夭
pub fn early_death(alive: Duration) -> bool {
    alive < STABLE_AFTER
}

/// quit 事件的结局分类：不带 reason = 用户关闭（不重拉）；带 reason
/// （`supervisor_lost`）或连接直接断开 = 崩溃类（走重拉）
pub fn is_user_stop(quit_reason: Option<&str>) -> bool {
    quit_reason.is_none()
}

/// 丢一次桌宠之后的失败计数：早夭 +1，跑满了清零（从长计议只防连环早夭）
pub fn failures_after_loss(consecutive_failures: u32, alive: Duration) -> u32 {
    if early_death(alive) {
        consecutive_failures.saturating_add(1)
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// 工具面裁决
// ---------------------------------------------------------------------------

/// 面板直调的来源标记（宿主 UI 直调链路给 `ctx.source` 的值）
pub const UI_SOURCE: &str = "ui-direct";

/// 仅面板可用的工具（launch / quit / auto_start）：唤出、关闭与「随网关
/// 启动自动拉起」都是人的操作，模型只能操作在场的桌宠，不能决定它的生死
pub const UI_ONLY_TOOLS: &[&str] = &["launch", "quit", "auto_start"];

/// 托管形态下不许写的配置键：桌宠随网关启停，开机自启没有意义（写的是
/// 当前用户 Run 注册表项）
pub const BLOCKED_CONFIG_KEYS: &[&str] = &["auto_run"];

/// `source` 是否来自桌宠面板
pub fn ui_only_allowed(source: &str) -> bool {
    source == UI_SOURCE
}

/// 工具是否仅面板可用
pub fn is_ui_only_tool(name: &str) -> bool {
    UI_ONLY_TOOLS.contains(&name)
}

/// 配置键是否被壳面拦截
pub fn blocked_config_key(key: &str) -> bool {
    BLOCKED_CONFIG_KEYS.contains(&key.trim())
}

/// 工具请求在某个阶段下的去向
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestVerdict {
    /// 直连桌宠
    Go,
    /// 桌宠在起来的路上——可以等一等再试
    Starting,
    /// 这个阶段发什么都到不了桌宠
    Refused,
}

pub fn request_verdict(phase: Phase) -> RequestVerdict {
    match phase {
        Phase::Running => RequestVerdict::Go,
        Phase::Starting | Phase::Backoff => RequestVerdict::Starting,
        Phase::Standby
        | Phase::UserStopped
        | Phase::GaveUp
        | Phase::ExecutorMissing
        | Phase::ExecutorIncompatible
        | Phase::Unavailable
        | Phase::Stopped => RequestVerdict::Refused,
    }
}

/// 「桌宠当前不可用」的人话原因（`last_error` 是监督线程记下的细节，可空）
pub fn refused_reason(phase: Phase, last_error: Option<&str>) -> String {
    let detail = last_error
        .filter(|e| !e.trim().is_empty())
        .map(|e| format!("：{e}"))
        .unwrap_or_default();
    match phase {
        Phase::UserStopped => {
            "桌宠已被用户关闭，没有在运行。用户可以在桌宠面板点「唤出」重新打开。".to_string()
        }
        Phase::GaveUp => format!(
            "桌宠连续启动失败，已停止自动拉起{detail}。可以在桌宠面板查看原因并点「唤出」重试。"
        ),
        Phase::ExecutorMissing => format!("找不到桌宠执行体 nemesisbot.exe{detail}"),
        Phase::ExecutorIncompatible => {
            format!("桌宠执行体不支持 pet 形态，需要支持 --pet-check 的版本{detail}")
        }
        Phase::Unavailable => "当前会话没有可交互的桌面，桌宠不可用".to_string(),
        Phase::Stopped => "桌宠插件已停机".to_string(),
        Phase::Standby => {
            "桌宠处于待机（默认不随网关自动拉起）。请在桌宠面板点「唤出」，或打开「随网关启动自动拉起」。"
                .to_string()
        }
        Phase::Starting | Phase::Backoff => "桌宠正在启动".to_string(),
        Phase::Running => String::new(),
    }
}

/// 唤出请求在某个阶段下的去向
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchVerdict {
    /// 已在运行
    AlreadyRunning,
    /// 正在启动的路上
    Starting,
    /// 需要监督线程从头再来一遍（用户关闭 / 熔断 / 执行体缺席或不兼容）：
    /// 重新定位执行体 + 重新预检 + 拉起——执行体是刚放进去的还是不兼容
    /// 判定出的瞬时错误，人点一次就该再试
    Relaunch,
    /// 面板唤出也解决不了（无桌面 / 已停机）
    Refused,
}

pub fn launch_verdict(phase: Phase) -> LaunchVerdict {
    match phase {
        Phase::Running => LaunchVerdict::AlreadyRunning,
        Phase::Starting | Phase::Backoff => LaunchVerdict::Starting,
        Phase::Standby
        | Phase::UserStopped
        | Phase::GaveUp
        | Phase::ExecutorMissing
        | Phase::ExecutorIncompatible => LaunchVerdict::Relaunch,
        Phase::Unavailable | Phase::Stopped => LaunchVerdict::Refused,
    }
}

/// 唤出请求发出去之后阶段回到这些值 = 这次唤出失败了（可以如实回错误）。
/// UserStopped 不在内——唤出本来就是对 UserStopped 的解法（重新打开）。
pub fn launch_failed(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::GaveUp
            | Phase::ExecutorMissing
            | Phase::ExecutorIncompatible
            | Phase::Unavailable
            | Phase::Stopped
    )
}

#[cfg(test)]
mod tests;
