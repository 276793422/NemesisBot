//! Inbox unit tests.

use super::*;

fn msg(content: &str) -> QueuedMessage {
    QueuedMessage {
        msg: nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            String::new(),
            "c1".to_string(),
            content.to_string(),
        )
        .with_session_key("web:c1".to_string())
        .with_metadata_map(Default::default()),
        timestamp: "2026-08-22T00:00:00Z".to_string(),
        priority: MessagePriority::Normal,
    }
}

/// 带 metadata 的消息构造器（priority_of / 高优先级用例）。
fn msg_with_meta(content: &str, metadata: Vec<(&str, &str)>) -> QueuedMessage {
    let mut m = msg(content);
    m.msg.metadata = metadata
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let priority = priority_of(&m.msg);
    m.priority = priority;
    m
}

// （引入）：优先级解析单点——metadata["priority"]
// trim + 大小写不敏感 == "high" 才是 High；缺键/空/未知值一律 Normal。
#[test]
fn test_priority_of_metadata() {
    let mut m = msg("x");
    assert_eq!(priority_of(&m.msg), MessagePriority::Normal);
    m.msg.metadata.insert("priority".into(), "high".into());
    assert_eq!(priority_of(&m.msg), MessagePriority::High);
    m.msg.metadata.insert("priority".into(), " HIGH ".into());
    assert_eq!(priority_of(&m.msg), MessagePriority::High);
    m.msg.metadata.insert("priority".into(), "High".into());
    assert_eq!(priority_of(&m.msg), MessagePriority::High);
    // 未知值不猜 → Normal。
    m.msg.metadata.insert("priority".into(), "urgent".into());
    assert_eq!(priority_of(&m.msg), MessagePriority::Normal);
    m.msg.metadata.insert("priority".into(), String::new());
    assert_eq!(priority_of(&m.msg), MessagePriority::Normal);
}

// High 插队语义——插到现有 High 连续段之后、第一个 Normal 之前
// （High 之间 FIFO；Normal 保持原有相对顺序）。
#[test]
fn test_high_priority_insertion_order() {
    let inbox = Inbox::new(16);
    let drain = |inbox: &Inbox, key: &str| -> Vec<String> {
        let mut out = Vec::new();
        while let Some(m) = inbox.claim_next_turn_head(key) {
            out.push(m.msg.content);
        }
        out
    };

    // Normal x2 后到 High → 插到队首（两个 Normal 之前）。
    inbox.enqueue_for_mode("a", msg("n1"), false);
    inbox.enqueue_for_mode("a", msg("n2"), false);
    inbox.enqueue_for_mode("a", msg_with_meta("h1", vec![("priority", "high")]), false);
    assert_eq!(drain(&inbox, "a"), vec!["h1", "n1", "n2"]);

    // High x2 后到 High → 排在现有 High 之后（High 之间 FIFO）。
    inbox.enqueue_for_mode("b", msg_with_meta("h1", vec![("priority", "HIGH")]), false);
    inbox.enqueue_for_mode(
        "b",
        msg_with_meta("h2", vec![("priority", " High ")]),
        false,
    );
    inbox.enqueue_for_mode("b", msg_with_meta("h3", vec![("priority", "high")]), false);
    assert_eq!(drain(&inbox, "b"), vec!["h1", "h2", "h3"]);

    // 混合段：n1, h1, n2 后到 h2 → 插到 h1 之后、n1 之前（High 恒在
    // 现有 Normal 之前；两个 High 保持 FIFO）。
    inbox.enqueue_for_mode("c", msg("n1"), false);
    inbox.enqueue_for_mode("c", msg_with_meta("h1", vec![("priority", "high")]), false);
    inbox.enqueue_for_mode("c", msg("n2"), false);
    inbox.enqueue_for_mode("c", msg_with_meta("h2", vec![("priority", "high")]), false);
    assert_eq!(drain(&inbox, "c"), vec!["h1", "h2", "n1", "n2"]);
}

// 软水位边界——容量 10，软水位 9。第 10 条 Normal（total=9 = 软水位）
// RejectedSoft（非 Rejected——硬上限未到）；同态下 High 与 steer 插话仍
// 放行；硬上限（total=10）一律 Rejected。
#[test]
fn test_soft_watermark_boundary() {
    let inbox = Inbox::new(10);
    use EnqueueOutcome::{QueuedForNextStep, QueuedForNextTurn, Rejected, RejectedSoft};

    // 填 9 条（到达时 total=0..=8 → 未到软水位，全部放行）。
    for i in 0..9 {
        assert_eq!(
            inbox.enqueue_for_mode("s", msg(&format!("n{i}")), false),
            QueuedForNextTurn
        );
    }
    // total=9 = 软水位：Normal → RejectedSoft。
    assert_eq!(inbox.enqueue_for_mode("s", msg("n9"), false), RejectedSoft);
    // 同态下 steer 插话不受软水位约束（进 next_step，total → 10）。
    assert_eq!(
        inbox.enqueue_for_mode("s", msg("!urgent"), true),
        QueuedForNextStep
    );
    // total=10 = 硬上限：连 High 也拒。
    assert_eq!(
        inbox.enqueue_for_mode("s", msg_with_meta("h2", vec![("priority", "high")]), false),
        Rejected
    );
    assert_eq!(inbox.enqueue_for_mode("s", msg("x"), false), Rejected);

    // High 旁路单独验证（不撞硬上限）：total=9 = 软水位时 High 仍放行。
    let inbox2 = Inbox::new(10);
    for i in 0..9 {
        let _ = inbox2.enqueue_for_mode("s2", msg(&format!("n{i}")), false);
    }
    assert_eq!(
        inbox2.enqueue_for_mode("s2", msg_with_meta("h", vec![("priority", "high")]), false),
        QueuedForNextTurn
    );

    // capacity=1：软水位.max(1) 与硬上限同值 → 语义退化为纯容量上限
    // （第 1 条入队后 total=1，后续一律硬拒），不产生「软水位 0 全拒死」
    // 的病理——这正是.max(1) 存在的意义。
    let tiny = Inbox::new(1);
    assert_eq!(
        tiny.enqueue_for_mode("t", msg("n1"), false),
        QueuedForNextTurn
    );
    assert_eq!(tiny.enqueue_for_mode("t", msg("n2"), false), Rejected);
    assert_eq!(
        tiny.enqueue_for_mode("t", msg_with_meta("h", vec![("priority", "high")]), false),
        Rejected
    );
}

#[test]
fn test_steer_detection() {
    assert!(is_steer_message("!stop"));
    assert!(is_steer_message("！别删"));
    assert!(is_steer_message("  ! trim first"));
    // ⚡ 主标记（2026-12-28 换标）：裸 ⚡ 与 ⚡️（带 VS16 两码元形态）都命中。
    assert!(is_steer_message("⚡ 停一下"));
    assert!(is_steer_message("⚡️ 带变体选择符"));
    assert!(is_steer_message("  ⚡ trim first"));
    assert!(!is_steer_message("hello"));
    assert!(!is_steer_message("what?!")); // mid-text ! is not a prefix
    assert!(!is_steer_message("")); // ⚡ 在句中不是前缀
    assert!(!is_steer_message("看看这个 ⚡ emoji"));
}

// Round-5 fix: the marker-strip rule lives in ONE place beside the
// detection rule — classification and stripping cannot drift.
#[test]
fn test_strip_steer_marker() {
    assert_eq!(strip_steer_marker("!stop"), "stop");
    assert_eq!(strip_steer_marker("！别删"), "别删");
    assert_eq!(strip_steer_marker("  !  spaced"), "spaced");
    // ⚡ 主标记：剥一位；VS16 变体选择符随标记一起吃掉（不残留内容开头）。
    assert_eq!(strip_steer_marker("⚡ 停一下"), "停一下");
    assert_eq!(strip_steer_marker("⚡️ 带变体选择符"), "带变体选择符");
    assert_eq!(strip_steer_marker("  ⚡  spaced"), "spaced");
    // Non-steer content comes back unchanged (including leading spaces).
    assert_eq!(strip_steer_marker("hello"), "hello");
    assert_eq!(strip_steer_marker("what?!"), "what?!");
    assert_eq!(strip_steer_marker(""), "");
    assert_eq!(strip_steer_marker("看看这个 ⚡ emoji"), "看看这个 ⚡ emoji");
    // Every message classified steer strips exactly one marker CHAR; every
    // non-steer message is a fixed point. （⚡️ 两码元形态剥两位：标记 +
    // VS16，单独断言，不进单字符循环。）
    for c in [
        "!x",
        "！中文",
        "plain",
        "?q",
        "!!double",
        "⚡x",
        "⚡中文",
        "⚡⚡双闪",
    ] {
        let stripped = strip_steer_marker(c);
        if is_steer_message(c) {
            assert_eq!(
                stripped.chars().count() + 1,
                c.trim_start().chars().count(),
                "{c} -> {stripped}"
            );
        } else {
            assert_eq!(stripped, c);
        }
    }
    assert_eq!(strip_steer_marker("⚡️x"), "x");
    // ⚡⚡ 转义：剥一位 → 字面 ⚡（shell `!!` 惯例同构）。
    assert_eq!(strip_steer_marker("⚡⚡字面闪电"), "⚡字面闪电");
}

#[test]
fn test_enqueue_routing_and_capacity() {
    let inbox = Inbox::new(3);
    // 软水位：容量 3 → soft = max(2,1) = 2。
    assert_eq!(
        inbox.enqueue("s", msg("normal one")),
        EnqueueOutcome::QueuedForNextTurn
    );
    assert_eq!(
        inbox.enqueue("s", msg("!urgent")),
        EnqueueOutcome::QueuedForNextStep
    );
    // total=2 已达软水位：普通消息软拒（不是硬拒——硬上限未到）。
    assert_eq!(
        inbox.enqueue("s", msg("normal two")),
        EnqueueOutcome::RejectedSoft
    );
    // High 不受软水位约束（补进第 3 格 = 硬上限）。
    assert_eq!(
        inbox.enqueue("s", msg_with_meta("high", vec![("priority", "high")])),
        EnqueueOutcome::QueuedForNextTurn
    );
    // 硬上限 3 已满 → 一律硬拒（steer 与 High 的软水位豁免不豁免硬上限）。
    assert_eq!(
        inbox.enqueue("s", msg("!another")),
        EnqueueOutcome::Rejected
    );
    assert_eq!(
        inbox.enqueue("s", msg("overflow")),
        EnqueueOutcome::Rejected
    );
    assert_eq!(inbox.pending("s"), (2, 1));
}

#[test]
fn test_claim_order_next_step_all_then_turn_head() {
    let inbox = Inbox::new(8);
    inbox.enqueue("s", msg("turn A"));
    inbox.enqueue("s", msg("!steer 1"));
    inbox.enqueue("s", msg("!steer 2"));
    inbox.enqueue("s", msg("turn B"));

    // claim_next_step takes ALL interjections in order.
    let stepped = inbox.claim_next_step("s");
    assert_eq!(stepped.len(), 2);
    assert_eq!(stepped[0].msg.content, "!steer 1");
    assert_eq!(stepped[1].msg.content, "!steer 2");
    assert!(!inbox.has_next_step("s"));

    // claim_next_turn_head takes exactly the HEAD.
    let head = inbox.claim_next_turn_head("s").unwrap();
    assert_eq!(head.msg.content, "turn A");
    let head2 = inbox.claim_next_turn_head("s").unwrap();
    assert_eq!(head2.msg.content, "turn B");
    assert!(inbox.claim_next_turn_head("s").is_none());
}

#[test]
fn test_abort_transfers_next_step() {
    let inbox = Inbox::new(8);
    inbox.enqueue("s", msg("turn A"));
    inbox.enqueue("s", msg("!steer"));
    inbox.transfer_next_step_to_next_turn("s");
    // Steer message survives, appended after the earlier turn message.
    let (turns, steps) = inbox.pending("s");
    assert_eq!((turns, steps), (2, 0));
    let h1 = inbox.claim_next_turn_head("s").unwrap();
    assert_eq!(h1.msg.content, "turn A");
    // Round-5 fix: the marker is STRIPPED on transfer — a late steer must
    // replay marker-free exactly like an in-turn claim, not leak the
    // routing `!` into the model's content.
    let h2 = inbox.claim_next_turn_head("s").unwrap();
    assert_eq!(h2.msg.content, "steer");
}

#[test]
fn test_per_session_isolation() {
    let inbox = Inbox::new(4);
    inbox.enqueue("a", msg("for a"));
    inbox.enqueue("b", msg("for b"));
    assert_eq!(inbox.pending("a"), (1, 0));
    assert_eq!(inbox.pending("b"), (1, 0));
    inbox.clear("a");
    assert_eq!(inbox.pending("a"), (0, 0));
    assert_eq!(inbox.pending("b"), (1, 0));
}

// Second-pass review fixes:
#[test]
fn test_queue_mode_routes_all_to_next_turn() {
    let inbox = Inbox::new(4);
    // steer disabled (Queue mode): '!' message still goes to next_turn.
    assert_eq!(
        inbox.enqueue_for_mode("s", msg("!urgent"), false),
        EnqueueOutcome::QueuedForNextTurn
    );
    assert_eq!(inbox.pending("s"), (1, 0));
    // steer enabled (Steer mode): same message goes to next_step.
    let inbox2 = Inbox::new(4);
    assert_eq!(
        inbox2.enqueue_for_mode("s", msg("!urgent"), true),
        EnqueueOutcome::QueuedForNextStep
    );
    assert_eq!(inbox2.pending("s"), (0, 1));
}

#[test]
fn test_late_steer_transfers_on_normal_turn_end() {
    // The post-turn handler now transfers unconditionally (was
    // cancelled-only) — a steer that missed the escape hatch becomes the
    // next turn's input instead of a stale out-of-context injection later.
    let inbox = Inbox::new(4);
    inbox.enqueue_for_mode("s", msg("!late"), true);
    // Normal end: transfer (same call the post-turn handler makes now).
    inbox.transfer_next_step_to_next_turn("s");
    assert_eq!(inbox.pending("s"), (1, 0));
}

// （cron 合闸）：同 job 待处理判定——next_turn / next_step
// 都算；不同 job / 用户消息（无 cron_job_id）不命中；取走后判定复位。
#[test]
fn test_has_pending_cron_job() {
    let inbox = Inbox::new(16);

    // 空队列：不命中。
    assert!(!inbox.has_pending_cron_job("s", "job-1"));

    // next_turn 中同 job：命中。
    inbox.enqueue_for_mode(
        "s",
        msg_with_meta("t1", vec![("cron_job_id", "job-1")]),
        false,
    );
    assert!(inbox.has_pending_cron_job("s", "job-1"));

    // 不同 job：不命中。
    assert!(!inbox.has_pending_cron_job("s", "job-2"));

    // 用户消息（无 cron_job_id）永不与之冲突：无 job id 判定路径天然不
    // 触达本函数，但同 job 字符串出现在用户 content 里也不能误判——
    // 判定只看 metadata。
    inbox.enqueue_for_mode("s", msg("cron_job_id=job-1 但这是用户文本"), false);
    assert!(inbox.has_pending_cron_job("s", "job-1")); // 仍由 t1 命中

    // 取走后复位。
    assert_eq!(
        inbox.claim_next_turn_head("s").unwrap().msg.metadata["cron_job_id"],
        "job-1"
    );
    assert!(!inbox.has_pending_cron_job("s", "job-1"));

    // next_step（steer 插话）中的同 job 也算。
    inbox.enqueue_for_mode(
        "s",
        msg_with_meta("!t2", vec![("cron_job_id", "job-1")]),
        true,
    );
    assert!(inbox.has_pending_cron_job("s", "job-1"));
}

// ---------------------------------------------------------------------------
// enqueue_steer（项3 子代理飞行中驾驶）：程序化 steer 直插 next_step。
// ---------------------------------------------------------------------------

#[test]
fn test_enqueue_steer_lands_next_step_without_marker() {
    let inbox = Inbox::new(8);
    // 无 `!` 前缀也进 next_step（语义本就是 steer，不经标记检测）。
    let out = inbox.enqueue_steer("s", msg("[父代理指令] 转向"));
    assert_eq!(out, EnqueueOutcome::QueuedForNextStep);
    let (nt, ns) = inbox.pending("s");
    assert_eq!((nt, ns), (0, 1), "只进 next_step，不动 next_turn");
    let batch = inbox.claim_next_step("s");
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].msg.content, "[父代理指令] 转向", "内容原样保留");
}

#[test]
fn test_enqueue_steer_ignores_soft_watermark_but_not_hard_cap() {
    let inbox = Inbox::new(8);
    // 软水位（90% = 7）之上 steer 仍入队（与 enqueue_for_mode 的 steer
    // 豁免同规则）——先填 7 条普通消息。
    for i in 0..7 {
        let out = inbox.enqueue_for_mode("s", msg(&format!("m{i}")), false);
        assert_eq!(out, EnqueueOutcome::QueuedForNextTurn);
    }
    let out = inbox.enqueue_steer("s", msg("steer 越过软水位"));
    assert_eq!(
        out,
        EnqueueOutcome::QueuedForNextStep,
        "steer 不受软水位约束"
    );
    // 此时 7 普通 + 1 steer = 8 = 容量：硬上限满，steer 不豁免。
    assert_eq!(
        inbox.enqueue_steer("s", msg("第 9 条")),
        EnqueueOutcome::Rejected
    );
}

// ---------------------------------------------------------------------------
// 系统通告 stash（2026-11-21 幻影通告根治）：独立于两条用户消息队列——
// 消费语义是「合并 system 注记」，混入 next_turn/next_step 即复发幻影。
// ---------------------------------------------------------------------------

fn notice_entry(channel: &str, chat_id: &str, content: &str) -> NoticeEntry {
    NoticeEntry {
        kind: nemesis_types::channel::NoticeKind::Events,
        channel: channel.to_string(),
        chat_id: chat_id.to_string(),
        content: content.to_string(),
    }
}

#[test]
fn test_notice_stash_drain_merge_and_routing() {
    let inbox = Inbox::new(8);
    assert!(!inbox.has_notices("s"));
    assert!(inbox.drain_notices_merged("s").is_none(), "空 stash → None");

    inbox.stash_notice(
        "s",
        notice_entry("web", "web:a", "Background job #1 finished"),
    );
    inbox.stash_notice(
        "s",
        notice_entry("rpc", "rpc:b", "Background job #2 finished"),
    );
    assert!(inbox.has_notices("s"));
    // 不占用户队列位（占位 = 幻影物化路径复发）。
    assert_eq!(inbox.pending("s"), (0, 0));

    let merged = inbox.drain_notices_merged("s").expect("two notices");
    assert_eq!(merged.count, 2);
    assert!(merged.content.contains("#1 finished"));
    assert!(merged.content.contains("#2 finished"));
    // 路由 = 最后一条通告的来源（回复回到通告来自的通道）。
    assert_eq!(merged.channel, "rpc");
    assert_eq!(merged.chat_id, "rpc:b");
    // 调用即清空：重复 drain 幂等。
    assert!(!inbox.has_notices("s"));
    assert!(inbox.drain_notices_merged("s").is_none());

    // 与用户队列互不干扰：同会话既有排队又有 stash，drain 只取通告。
    inbox.enqueue_for_mode("s", msg("用户消息"), false);
    inbox.stash_notice("s", notice_entry("web", "web:a", "job #3 done"));
    assert_eq!(inbox.pending("s"), (1, 0));
    let merged = inbox.drain_notices_merged("s").unwrap();
    assert_eq!(merged.content, "job #3 done");
    assert_eq!(inbox.pending("s"), (1, 0), "用户队列原样");
}

#[test]
fn test_notice_stash_entry_truncation_and_cap_drops_oldest() {
    let inbox = Inbox::new(8);
    // 单条超长截断（诚实注记）。
    let long = "长".repeat(NOTICE_STASH_ENTRY_CAP + 100);
    inbox.stash_notice("s", notice_entry("web", "c", &long));
    let merged = inbox.drain_notices_merged("s").unwrap();
    let expected = "长".repeat(NOTICE_STASH_ENTRY_CAP);
    assert_eq!(
        merged.content,
        format!("{expected} …[通告超长已截断]"),
        "单条超长截断带注记"
    );

    // 条数上限：stash 超限丢最旧（通告是信息不是指令，合闸优先）。
    for i in 0..NOTICE_STASH_CAP + 5 {
        inbox.stash_notice("s", notice_entry("web", "c", &format!("job{i}")));
    }
    let merged = inbox.drain_notices_merged("s").unwrap();
    assert!(
        !merged.content.contains("job0"),
        "最旧条目被丢弃（cap={NOTICE_STASH_CAP}）"
    );
    assert!(
        merged
            .content
            .contains(&format!("job{}", NOTICE_STASH_CAP + 4)),
        "最新条目在库"
    );
    // 合并 count = 实际保留条数（cap 封顶）。
    assert_eq!(merged.count, NOTICE_STASH_CAP);
}

#[test]
fn test_notice_merge_total_cap_truncates_with_disclosure() {
    let inbox = Inbox::new(8);
    // 构造：8 条 × 3500 字符（单条低于 4000 条目截断帽——截断注记是另一
    // 个测试的职责），合计 28014 > 24000 合并总量帽 → 按序保留可容纳的
    // 条数、截丢其余、注记披露丢弃条数。
    let unit = 3500;
    let mk_big = |c: char| c.to_string().repeat(unit);
    for c in ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'] {
        inbox.stash_notice("s", notice_entry("web", "c", &mk_big(c)));
    }
    let merged = inbox.drain_notices_merged("s").unwrap();
    assert_eq!(merged.count, 8, "count 反映 stash 条数（含被截丢的）");
    // 保留循环：used 累计到第 7 条超帽（6×3500=21000 可容纳，第 7 条
    // 21000+3500>24000 截停）→ 保留 a..f 共 6 条，丢弃 g、h。
    assert!(merged.content.starts_with(&mk_big('a')), "按序保留第一条");
    assert!(
        merged.content.contains(&mk_big('f')) && !merged.content.contains(&mk_big('g')),
        "保留到 f、从 g 起截丢"
    );
    assert!(
        merged.content.contains("2 条通告因合并超长未注入"),
        "丢弃注记诚实披露"
    );
}

#[test]
fn test_notice_clear_symmetry_with_queues() {
    let inbox = Inbox::new(8);
    inbox.enqueue_for_mode("s", msg("用户消息"), false);
    inbox.stash_notice("s", notice_entry("web", "c", "job done"));
    // clear 摘除整个 SessionQueues（含 notices）——清窗语义对称，不留
    // 孤儿 stash。
    inbox.clear("s");
    assert_eq!(inbox.pending("s"), (0, 0));
    assert!(!inbox.has_notices("s"));
    assert!(inbox.drain_notices_merged("s").is_none());
}

// 合并框注（单一真相源）：轮边界注入与收口合成通告轮共用同一文案。
#[test]
fn test_frame_merged_notices_framing() {
    let framed = frame_merged_notices("Background job #1 finished");
    assert!(framed.contains("[系统通告]"));
    assert!(framed.contains("Background job #1 finished"));
}

// ---- peek 只读快照（2026-11-24 资源看板「等待队列」气泡数据源）----

#[test]
fn test_peek_returns_both_queues_in_fifo_order() {
    let inbox = Inbox::new(8);
    inbox.enqueue("s", msg("turn A"));
    inbox.enqueue("s", msg("!steer 1"));
    inbox.enqueue("s", msg("!steer 2"));
    let _ = inbox.enqueue_for_mode(
        "s",
        msg_with_meta("turn B", vec![("priority", "high")]),
        true,
    );
    let peek = inbox.peek("s");
    // 插队组在上（next_step）、排队组在下（next_turn），组内按队列序。
    assert_eq!(peek.steer.len(), 2);
    assert_eq!(peek.steer[0].content, "!steer 1");
    assert_eq!(peek.steer[1].content, "!steer 2");
    assert_eq!(peek.follow_up.len(), 2);
    // High 优先级插到 next_turn 队首（第一个 Normal 之前——文档化插入序），
    // peek 诚实反映真实执行顺序。
    assert_eq!(peek.follow_up[0].content, "turn B");
    assert_eq!(peek.follow_up[1].content, "turn A");
    assert_eq!(peek.follow_up[0].priority, "high");
    assert_eq!(peek.follow_up[1].priority, "normal");
    assert_eq!(peek.capacity, 8);
    // sender/timestamp 字段非空（与 QueuedMessage 同源）。
    assert_eq!(peek.steer[0].timestamp, "2026-08-22T00:00:00Z");
}

#[test]
fn test_peek_is_read_only() {
    let inbox = Inbox::new(8);
    inbox.enqueue("s", msg("turn A"));
    inbox.enqueue("s", msg("!steer 1"));
    // peek 前后计数不变（绝不动队列）。
    let _ = inbox.peek("s");
    assert_eq!(inbox.pending("s"), (1, 1));
    let _ = inbox.peek("s");
    assert_eq!(inbox.pending("s"), (1, 1));
    // peek 后消费链照常（peek 不产生任何副作用）。
    let stepped = inbox.claim_next_step("s");
    assert_eq!(stepped.len(), 1);
    assert_eq!(stepped[0].msg.content, "!steer 1");
    let head = inbox.claim_next_turn_head("s").unwrap();
    assert_eq!(head.msg.content, "turn A");
}

#[test]
fn test_peek_unknown_session_is_empty_snapshot() {
    let inbox = Inbox::new(4);
    let peek = inbox.peek("nope");
    assert!(peek.steer.is_empty());
    assert!(peek.follow_up.is_empty());
    assert_eq!(peek.capacity, 4);
}

#[test]
fn test_peek_truncates_overlong_content_with_note() {
    let long = "x".repeat(9000);
    let inbox = Inbox::new(8);
    inbox.enqueue("s", msg(&long));
    let peek = inbox.peek("s");
    let c = &peek.follow_up[0].content;
    // 头 8000 字保留 + 截断注记含真实总字数。
    assert_eq!(
        c.chars().count(),
        8000 + "…（已截断，共 9000 字）".chars().count()
    );
    assert!(c.starts_with(&"x".repeat(8000)));
    assert!(c.contains("已截断，共 9000 字）"));
    // 上限内原样返回（无注记）。
    let inbox2 = Inbox::new(8);
    inbox2.enqueue("s", msg("short"));
    assert_eq!(inbox2.peek("s").follow_up[0].content, "short");
}

#[test]
fn test_peek_truncation_is_char_boundary_safe() {
    // 多字节 CJK 逐字填到跨界长度——chars().take 按字符切，不 panic 不切半字。
    let cjk: String = "汉".repeat(8500);
    let inbox = Inbox::new(8);
    inbox.enqueue("s", msg(&cjk));
    let peek = inbox.peek("s");
    let c = &peek.follow_up[0].content;
    assert!(c.starts_with(&"汉".repeat(8000)));
    assert!(c.contains("已截断，共 8500 字）"));
}

// ===========================================================================
// BUG-20261202-032：holds_persisted 活阴影判定——持有区握有「镜像序列化
// 集合」内的活条目（Instruction 类排队行 / 通告 stash 非空）= true，侧车
// 是活写穿镜像非孤儿，A3 sweeper 必须跳过 take（否则 busy 闸重持有 →
// 每 10s sweep 指数级复制）。User 类排队行不落盘（mirror_session_state
// 序列化过滤），不得触发 true（否则孤儿 hydrate 被 user 队列误挡）。
// ===========================================================================

fn instruction_msg(content: &str) -> QueuedMessage {
    QueuedMessage {
        msg: nemesis_types::channel::InboundMessage::instruction(
            nemesis_types::channel::InstructionKind::BoardDispatch,
            "web",
            "c1",
            "web:c1",
            content,
        ),
        timestamp: "2026-12-02T00:00:00Z".to_string(),
        priority: MessagePriority::Normal,
    }
}

#[test]
fn holds_persisted_true_for_instruction_rows_and_notice_stash() {
    // 空 → false（孤儿臂判定基准）。
    let inbox = Inbox::new(8);
    assert!(!inbox.holds_persisted("s"));
    // User 类排队行 → false（user 行不进镜像，不构成活阴影）。
    inbox.enqueue("s", msg("hello"));
    assert!(!inbox.holds_persisted("s"));
    // Instruction 排队行 → true（iqueue 镜像的序列化对象）。
    inbox.enqueue("s", instruction_msg("board dispatch"));
    assert!(inbox.holds_persisted("s"));
    // next_step（steer 槽）中的 Instruction 行同样算持有。
    let inbox2 = Inbox::new(8);
    inbox2.enqueue_steer("s2", instruction_msg("steer instruction"));
    assert!(inbox2.holds_persisted("s2"));
}

#[test]
fn holds_persisted_true_for_notice_stash_and_clears_on_drain() {
    let inbox = Inbox::new(8);
    inbox.stash_notice(
        "s",
        NoticeEntry {
            kind: nemesis_types::channel::NoticeKind::Events,
            channel: "web".to_string(),
            chat_id: "c1".to_string(),
            content: "build done".to_string(),
        },
    );
    assert!(inbox.holds_persisted("s"));
    // drain 清空 stash → false（镜像随之删，孤儿臂恢复判定资格）。
    let merged = inbox.drain_notices_merged("s");
    assert!(merged.is_some());
    assert!(!inbox.holds_persisted("s"));
}

#[test]
fn holds_persisted_false_for_unknown_session_and_user_only_queue() {
    let inbox = Inbox::new(8);
    assert!(!inbox.holds_persisted("ghost"));
    // 混合队列：user 行 + 已 claim 空 → false。纯 user 队列即使满也不误判。
    let inbox2 = Inbox::new(4);
    inbox2.enqueue("u", msg("m1"));
    inbox2.enqueue("u", msg("m2"));
    assert!(!inbox2.holds_persisted("u"));
}
