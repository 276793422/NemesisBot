//! 监督决策的纯函数面：阶段枚举、时序参数、退避 / 熔断 / 存活判定、工具面
//! 裁决与配置写拦截。没有 IO、没有时钟——状态机的每一步判定都从这里出，
//! 测试直接钉死。

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 监督阶段（对外可见的状态；序列化为 snake_case，`np_status` 与工具回包共用）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// 正在拉起执行体、等桌宠上线（hub 反连可查到身份）
    Starting,
    /// 桌宠在场（state 轮询与工具请求可达）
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
    /// 拉起执行体后等桌宠上线的上限（轮询 hub 查询直到 state 有身份）
    pub handshake_wait: Duration,
    /// 等桌宠上线期间的复查步长
    pub handshake_poll: Duration,
    /// 状态轮询的应答等待（桌宠服务线程对引擎 2 秒超时，留余量）
    pub probe_state_timeout: Duration,
    /// 工具请求的应答等待
    pub command_timeout: Duration,
    /// 监督线程每拍的观察粒度（子进程退出观察按这个步长轮询）
    pub event_tick: Duration,
    /// 状态轮询间隔：在场期间定期向桌宠查 state——既是身份/版本刷新，
    /// 也是无句柄桌宠（接管形态）的死亡探针（进程退出 → hub 链路掉 →
    /// 下一拍查询不可达）。缺省 3 秒：死亡检出 ≤ 一拍余量，quit 工具的
    /// 5 秒等待窗口也盖得住
    pub state_poll_interval: Duration,
    /// 丢失桌宠后等后继实例的窗口（崩溃兜底 3 秒后重拉，给足启动时间；
    /// 同时也是 ws_link 瞬时断连的 blip 保护窗——窗口内重连上来的桌宠
    /// 直接接管，不触发重拉）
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
    /// quit 指令送达后等桌宠自行退出的窗口，超时走强制结束兜底
    /// （[`crate::platform::terminate_pid_verified`]）。生产 5 秒，测试注入
    /// 毫秒级
    pub quit_kill_wait: Duration,
    /// 退避阶梯的单位时长（第 n 次失败的退避 = [`backoff_secs`] × 本值；
    /// 生产 1 秒，测试注入毫秒级）
    pub backoff_unit: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            handshake_wait: Duration::from_secs(10),
            handshake_poll: Duration::from_millis(200),
            probe_state_timeout: Duration::from_secs(3),
            command_timeout: Duration::from_secs(3),
            event_tick: Duration::from_millis(200),
            state_poll_interval: Duration::from_secs(3),
            successor_wait: Duration::from_secs(8),
            reprobe_step: Duration::from_millis(500),
            slow_poll: Duration::from_secs(5),
            user_stop_watch: Duration::from_secs(3),
            precheck_timeout: Duration::from_secs(3),
            stop_wait: Duration::from_secs(1),
            estop_stop_timeout: Duration::from_millis(2500),
            tool_start_wait: Duration::from_secs(15),
            quit_kill_wait: Duration::from_secs(5),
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

/// 干净退出的观察描述（退出码 0）。B3 起壳与 gateway 同进程同生死，pet 侧
/// 监督者租约不会在壳活着时丢失，`supervisor_lost` 自退形态没有壳侧观察者；
/// 退出观察改为按子进程退出码分类：0 = 用户关闭（quit 指令 / 面板关闭 /
/// 正常自退），非 0 = 崩溃类。单一真相源——[`ChildProcess::try_exit`]（生产）
/// 与测试替身共用这一串，字面量不许漂移。
pub fn clean_exit_desc() -> &'static str {
    "退出码 0"
}

/// 子进程退出观察的结局分类：退出码 0（[`clean_exit_desc`]）= 用户关闭
/// （不重拉）；其余（非 0 退出码 / 无描述的进程消失）= 崩溃类（走重拉）
pub fn is_user_stop(exit_desc: Option<&str>) -> bool {
    exit_desc == Some(clean_exit_desc())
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
/// 启动自动拉起」都是人的操作，模型只能操作在场的桌宠，不能决定它的生死。
/// 注意这里的 `auto_start` 是**壳工具**（随网关自动拉起），与 act 动作词表
/// 里的同名 `auto_start`（桌宠自主模式开关，proto ACT_ACTIONS 正主）是两物
pub const UI_ONLY_TOOLS: &[&str] = &["launch", "quit", "auto_start"];

/// act 动作词表里仅面板可用的生死类动作。只含 launch / quit——「auto_start」
/// 在 act 词表里是自主模式开关，不许因与壳工具同名被拦（BUG-20261230-005：
/// act 的生死闸曾误用 [`UI_ONLY_TOOLS`]，把自主模式开关错杀成 ui-only）
pub const UI_ONLY_ACT_ACTIONS: &[&str] = &["launch", "quit"];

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

/// act 动作是否仅面板可用（生死类；与 [`is_ui_only_tool`] 分清——工具名
/// 清单里有 auto_start，动作词表里没有）
pub fn is_ui_only_act_action(name: &str) -> bool {
    UI_ONLY_ACT_ACTIONS.contains(&name)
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
