//! [`crate::commands::gateway::ctx::cron_inject_tick`] 单测（BUG-20261214-021
//! 回归锁）：cron tick 注入消费总线接受度——零订阅者必须 Err（本次未投递
//! 进 run history），有订阅者必须 Ok。旧形态 fire-and-forget 把丢注入记成
//! Ok 成功（假成功掩盖丢拍）。

use super::cron_inject_tick;
use nemesis_bus::MessageBus;
use nemesis_types::channel::InboundMessage;

fn tick_msg() -> InboundMessage {
    InboundMessage::instruction(
        nemesis_types::channel::InstructionKind::CronTick,
        "web",
        "web:test-conn",
        "agent:main:session:cron-inject-test",
        "测试触发",
    )
}

/// 零订阅者（agent 重启窗口/停机形态）→ Err——「本次未投递」属实。
/// 突变验证：cron_inject_tick 改回忽略返回值的 fire-and-forget 本测必红。
#[test]
fn inject_rejected_without_receivers_reports_err() {
    let bus = MessageBus::new();
    let err = cron_inject_tick(&bus, tick_msg())
        .expect_err("零订阅者必须 Err（本次未投递进 run history）");
    assert!(err.contains("未投递"), "错误信息必须诚实标注未投递：{err}");
}

/// 有订阅者（生产常态 = AgentLoop 订阅在先）→ Ok 且订阅者真实收到。
#[test]
fn inject_accepted_with_receivers_reports_ok() {
    let bus = MessageBus::new();
    let mut rx = bus.subscribe_inbound();
    cron_inject_tick(&bus, tick_msg()).expect("有订阅者必须 Ok");
    assert!(rx.try_recv().is_ok(), "报 Ok 时订阅者必须真实收到消息");
}
