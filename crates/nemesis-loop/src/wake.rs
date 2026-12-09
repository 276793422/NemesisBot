//! 唤醒计算 + 预算判定 + sweep 纯逻辑（驱动器的全部裁决）。
//!
//! [`sweep_loop`] 是唯一裁决入口：单条 loop 在给定时刻的动作
//! （Wake / Park / None）。宿主（gateway 驱动器）消费返回值执行注入与
//! 落盘——本模块零 IO，全可单测。

use crate::state::{cap_text, wall_clock_elapsed_secs, LoopState, LoopStatus};

/// 唤醒消息标记（注入内容前缀——脚本模型/测试按此识别唤醒轮）。
pub const WAKE_MARKER: &str = "[循环:";
/// 唤醒消息引用的进度尾条数。
const PROGRESS_TAKE: usize = 3;

/// 预算耗尽维度名（None = 未耗尽）。
pub fn budget_exhausted(st: &LoopState, now_ms: i64) -> Option<&'static str> {
    let b = &st.budget;
    if b.max_turns_total > 0 && st.spent.turns >= b.max_turns_total {
        return Some("max_turns_total");
    }
    if b.wall_clock_budget_secs > 0
        && wall_clock_elapsed_secs(st.started_at_ms, now_ms) >= b.wall_clock_budget_secs
    {
        return Some("wall_clock_budget_secs");
    }
    if b.max_tokens > 0 && st.spent.tokens >= b.max_tokens {
        return Some("max_tokens");
    }
    None
}

/// 计算下次唤醒。三态：`delay_secs`（一次性，epoch = now + delay）/
/// `cron`（周期，croner 取下一次发生）/ 两者互斥校验。返回
/// `(next_wake_ms, cron)` ——cron 形态第二元 Some（唤醒后重算依据）。
pub fn compute_next_wake(
    now_ms: i64,
    delay_secs: Option<u64>,
    cron: Option<&str>,
) -> Result<(Option<i64>, Option<String>), String> {
    match (delay_secs, cron) {
        (Some(_), Some(_)) => Err("delay_secs 与 cron 互斥，只能给一个".to_string()),
        (None, None) => Err("缺少 delay_secs 或 cron（必给其一）".to_string()),
        (Some(d), None) => {
            if d == 0 {
                return Err("delay_secs 必须大于 0".to_string());
            }
            // 受检换算（BUG-20261117-053）：旧的 `(d as i64) * 1000` 在超大
            // delay_secs 下双重失守——`d as i64` 符号翻转（d > i64::MAX →
            // 负值）、乘法在 debug panic / release 回绕；负/回绕值把唤醒排
            // 进过去 = busy wake 僵尸循环。与 cron 命令 `--every` 的受检换算
            //（nemesis_cron::secs_to_ms_checked，BUG 同款先例）同纪律；本地
            // 实现避免为本三行 std 算术给零 tokio 内核 crate 引入 nemesis-cron
            // 依赖（其拖 tokio/chrono-tz/rand/taskstore，IoT 常编译面不合算）。
            let delay_ms = i64::try_from(d)
                .ok()
                .and_then(|d| d.checked_mul(1000))
                .ok_or_else(|| format!("delay_secs {d} 秒超出可表示范围（毫秒溢出）"))?;
            let next = now_ms
                .checked_add(delay_ms)
                .ok_or_else(|| format!("delay_secs {d} 秒超出可表示范围（唤醒时间戳溢出）"))?;
            Ok((Some(next), None))
        }
        (None, Some(expr)) => {
            let next = cron_next_ms(now_ms, expr)?;
            Ok((Some(next), Some(expr.to_string())))
        }
    }
}

/// croner 解析 + 下一次发生（本地时区语义，nemesis-cron 同口径）。
fn cron_next_ms(now_ms: i64, expr: &str) -> Result<i64, String> {
    use std::str::FromStr;
    let cron = croner::Cron::from_str(expr).map_err(|e| format!("cron 表达式无效: {e}"))?;
    let now = chrono::DateTime::from_timestamp_millis(now_ms)
        .map(|dt| dt.with_timezone(&chrono::Local))
        .unwrap_or_else(chrono::Local::now);
    cron.find_next_occurrence(&now, false)
        .map(|dt| dt.with_timezone(&chrono::Local).timestamp_millis())
        .map_err(|e| format!("计算下次唤醒失败: {e}"))
}

/// epoch ms → 人读本地时间（工具回执/WSAPI 展示面）。
pub fn format_wake_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S %Z")
                .to_string()
        })
        .unwrap_or_else(|| format!("<epoch {ms}>"))
}

/// 单条 loop 的 sweep 裁决。返回：
/// - [`SweepOutcome::Wake`]：到期且预算未耗尽——宿主注入消息后必须落盘
///   （spent/next_wake 已在 st 上更新）；
/// - [`SweepOutcome::Park`]：预算耗尽——宿主落盘留痕（status 已置 parked）；
/// - None：无动作（非 active / 未排程 / 未到期 / estop 冻结）。
///
/// estop 冻结语义：true 时恒 None（零动作——wake 留到期，release 后下一
/// 个 sweep 补投；预算停车同样冻结，不借急停窗口偷改状态）。
pub fn sweep_loop(st: &mut LoopState, now_ms: i64, estop: bool) -> Option<SweepOutcome> {
    if estop || st.status != LoopStatus::Active {
        return None;
    }
    // 预算闸优先于唤醒：耗尽即停车（哪怕本无到期唤醒——状态诚实优先）。
    if let Some(dim) = budget_exhausted(st, now_ms) {
        st.status = LoopStatus::Parked;
        // BUG-20261206-084（R4044/F1 决策 D1.a 用户拍板）：cron 排程保留——
        // 预算停车是「资金暂停」不是「排程作废」，cron 表达式仍然有效；
        // resume 回 active 后 sweep 自愈重算下次唤醒（下方 next_wake 缺失
        // 自愈块），纯人配置的周期 loop 不再永久静默。cron 重算失败臂
        // （下方）仍清 cron：表达式已坏，清是应得的。
        if st.cron.is_some() {
            st.next_wake_ms = None;
        }
        // BUG-20261206-100：一次性形态 next_wake 就是整份排程（无表达式可
        // 重算），清它才是真「排程作废」——保留，resume 后首个 sweep 预算
        // 过闸按 durable 语义补投（与人 pause 不清排程、estop release 补投
        // 同语义链）。
        st.push_progress(
            now_ms,
            format!(
                "[parked] 预算耗尽（{dim}），已停车转人工——唤醒排程保留，resume 调整 budget 后自动恢复唤醒"
            ),
        );
        return Some(SweepOutcome::Park { dim });
    }
    // BUG-20261206-084：resume 自愈——预算停车清了 next_wake 却保留 cron，
    // resume 回 active 后首个 sweep 在此按表达式重排；否则 cron loop
    // next_wake 恒空、due 恒假，永不唤醒。坏表达式走与唤醒后重算相同的
    // cron_invalid 停车臂（清 cron）。
    if st.next_wake_ms.is_none() {
        if let Some(expr) = st.cron.clone() {
            match cron_next_ms(now_ms, &expr) {
                Ok(next) => st.next_wake_ms = Some(next),
                Err(e) => {
                    st.status = LoopStatus::Parked;
                    st.cron = None;
                    st.push_progress(now_ms, format!("[parked] cron 重算失败（{e}），已停车"));
                    return Some(SweepOutcome::Park {
                        dim: "cron_invalid",
                    });
                }
            }
        }
    }
    let due = st.next_wake_ms.map(|w| w <= now_ms).unwrap_or(false);
    if !due {
        return None;
    }
    // BUG-20261205-048：turn 计数移到投递裁决之后——cron 重算失败停车并未
    // 投递任何唤醒，旧序先 +1 会让本次凭空消耗预算（幻影 turn）。
    // cron 周期 → 重算下次；一次性 → 清排程（agent 须再 loops(action=wakeup)
    // ——自配速核心：下次何时醒来由 agent 自己决定）。
    if let Some(expr) = st.cron.clone() {
        match cron_next_ms(now_ms, &expr) {
            Ok(next) => st.next_wake_ms = Some(next),
            Err(e) => {
                // 表达式失效（历史遗留坏值）→ 诚实停车，不带病排程。
                st.status = LoopStatus::Parked;
                st.next_wake_ms = None;
                st.cron = None;
                st.push_progress(now_ms, format!("[parked] cron 重算失败（{e}），已停车"));
                return Some(SweepOutcome::Park {
                    dim: "cron_invalid",
                });
            }
        }
    } else {
        st.next_wake_ms = None;
    }
    // BUG-20261205-046：saturating——盘上坏值 u64::MAX 裸 +1 debug panic
    // （驱动器任务死亡）/ release 回绕清零（账面谎报）。
    st.spent.turns = st.spent.turns.saturating_add(1);
    let message = wake_message(st, now_ms);
    Some(SweepOutcome::Wake { message })
}

/// 组装唤醒注入消息（计划钦定文案骨架：目标 + 进度尾部 + 自主决策提示）。
///
/// 消费侧封顶（BUG-20261128-012 存量兜底）：入口闸落地前已落盘的超长
/// goal/进度条目，注入会话（LLM 上下文）前同样封顶——消费点防线不依赖
/// 写入点纪律。
fn wake_message(st: &LoopState, _now_ms: i64) -> String {
    let mut msg = format!(
        "{WAKE_MARKER}{}] 继续你的目标：{}\n\n",
        st.id,
        cap_text(&st.goal)
    );
    let tail = st.progress_tail(PROGRESS_TAKE);
    if tail.is_empty() {
        msg.push_str("（尚无进度记录）\n\n");
    } else {
        msg.push_str("进度尾部：\n");
        for e in tail {
            msg.push_str(&format!("- {}\n", cap_text(&e.text)));
        }
        msg.push('\n');
    }
    msg.push_str("你来决定继续/调整/收尾：继续则 loops(action=wakeup) 安排下次唤醒（可带 note 记录进度）；完成则 loops(action=finish) 总结收尾；中途要停可 loops(action=pause)（恢复需人）。");
    msg
}

/// sweep 裁决结果（宿主消费：注入 + 落盘 / 仅落盘）。
#[derive(Debug, Clone, PartialEq)]
pub enum SweepOutcome {
    /// 注入 message 到绑定会话，然后落盘。
    Wake { message: String },
    /// 仅落盘（status=parked + progress 留痕已写入 st）。
    Park { dim: &'static str },
}
