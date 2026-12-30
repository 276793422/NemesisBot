// BUG-20261230-018（016 同族横扫收尾）回归锁：主聊天入站发布接受度消费。
// 旧形态（语句位 `bus.publish_inbound(inbound); debug!("published")`）：
// 总线拒绝（零订阅者，agent loop 重启/停机窗口）时用户行已入环+回声，
// 无条件成功日志谎报投递。本测钉 helper 的 bool 诚实契约（016 同款
// 钉法——016 亦钉构造函数返回 bool 非日志文本）；泵侧 warn/debug 分支
// 为结构性行为（本仓无日志捕获测试基建）。
#[test]
fn publish_ingress_inbound_consumes_bus_acceptance_bug20261230_018() {
    let bus = std::sync::Arc::new(nemesis_bus::MessageBus::new());
    let mk = || {
        nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            "tester".to_string(),
            "chat-018".to_string(),
            "hello".to_string(),
        )
    };

    // ① 零订阅者 → false（拒绝必须诚实返回 false；旧形态被语句位吞掉后
    //    由 debug 成功日志谎报）。
    assert!(
        !super::publish_ingress_inbound(&bus, mk(), "s1", "tester", "chat-018"),
        "总线拒绝必须 false（016 同族诚实契约）"
    );

    // ② 订阅者在 → true + 订阅者真实收到（报 true 时账实相符）。
    let mut rx = bus.subscribe_inbound();
    assert!(
        super::publish_ingress_inbound(&bus, mk(), "s1", "tester", "chat-018"),
        "有订阅者必须 true"
    );
    assert!(rx.try_recv().is_ok(), "报 true 时订阅者必须真实收到消息");
}
