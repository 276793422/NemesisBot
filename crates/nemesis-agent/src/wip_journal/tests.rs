//! wip 侧车单测（独立测试文件——仓内内联测试纪律）。
//! 覆盖：注册/追加/折叠全生命周期、未注册静默、消费即删+pending 一次
//! 性、跨实例（模拟重启）消费、滚动上限、per-session 隔离、空 key 全
//! no-op、事件 serde round-trip、注入节渲染契约。

use super::*;

/// 每测试唯一会话键（v3 双根感知，D21）：裸键在测试构建下定形进**进程级
/// 共享** singleton 树——通用键（"s1" 等）若被同进程其他测试定形，register
/// 的纯读分派会命中树内 home/wip.jsonl，tempdir 平面断言落空。legacy 键
/// （不分配档）永不带锚 → 写读恒平面，与各测试 tempdir root 自洽。
fn unique_key(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("agent:{tag}{nanos}:session:legacy")
}

#[test]
fn test_register_append_fold_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    let sk = unique_key("lc");
    let flat_name = format!(
        "{}.jsonl",
        nemesis_utils::sanitize::sanitize_path_segment(&sk)
    );

    j.register(root, &sk);
    assert_eq!(j.live_count(), 1);
    let path = root.join("logs").join("wip").join(flat_name);
    assert!(path.parent().unwrap().exists());

    j.append(
        &sk,
        WipEvent::ToolStart {
            ts: WipEvent::now_ms(),
            call_id: "c1".into(),
            tool: "exec".into(),
            args: "ls".into(),
        },
    );
    j.append(
        &sk,
        WipEvent::ToolEnd {
            ts: WipEvent::now_ms(),
            call_id: "c1".into(),
            ok: true,
            dur_ms: 42,
            result: "ok".into(),
        },
    );
    j.append(
        &sk,
        WipEvent::Text {
            ts: WipEvent::now_ms(),
            text: "正在查看目录".into(),
        },
    );

    let raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(raw.lines().count(), 3, "三个事件 = 三行 JSONL");

    // 折叠：文件删、注册表清。
    assert!(j.fold(&sk));
    assert_eq!(j.live_count(), 0);
    assert!(!path.exists());
    // 幂等：二次 fold 无操作。
    assert!(!j.fold(&sk));
}

#[test]
fn test_append_without_register_is_silent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    // 未注册 key（detached 子代理形态）：追加零写、无 panic。
    j.append(
        "detached-key",
        WipEvent::ToolStart {
            ts: 0,
            call_id: "c".into(),
            tool: "exec".into(),
            args: "x".into(),
        },
    );
    assert!(!root.join("logs").join("wip").exists());
    assert_eq!(j.live_count(), 0);
    // fold 未注册 key 同样无操作。
    assert!(!j.fold("detached-key"));
}

#[test]
fn test_consume_stages_pending_and_register_truncates() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    // 唯一 legacy 键（D21）：通用裸键会被同进程其他测试定形进共享
    // singleton 树，register 分派进树 → tempdir 平面断言落空。
    let sk = unique_key("consume");
    j.register(root, &sk);
    j.append(
        &sk,
        WipEvent::ToolStart {
            ts: 1_700_000_000_000,
            call_id: "c1".into(),
            tool: "web_fetch".into(),
            args: "https://example.com".into(),
        },
    );

    // 消费只暂存不删盘（崩溃韧性：连续硬杀现场不回退）。
    assert!(j.consume_previous(root, &sk));
    assert!(
        root.join("logs")
            .join("wip")
            .join(format!(
                "{}.jsonl",
                nemesis_utils::sanitize::sanitize_path_segment(&sk)
            ))
            .exists(),
        "消费不删文件——截断收口在 register"
    );
    let rendered = j.pending_for(&sk).expect("pending 已挂表");
    assert!(rendered.contains("web_fetch"), "渲染含工具名原文");
    assert!(rendered.contains("https://example.com"), "渲染含参数原文");
    // peek 语义：同一 turn 多轮构建拿到同一文本（字节稳定）。
    assert_eq!(j.pending_for(&sk).as_deref(), Some(rendered.as_str()));

    // register 截断：旧现场删除，本轮从空文件写自己的事件。
    j.register(root, &sk);
    j.append(
        &sk,
        WipEvent::Text {
            ts: 1_700_000_000_100,
            text: "本轮自己的事件".into(),
        },
    );
    let raw = std::fs::read_to_string(root.join("logs").join("wip").join(format!(
        "{}.jsonl",
        nemesis_utils::sanitize::sanitize_path_segment(&sk)
    )))
    .unwrap();
    assert_eq!(raw.lines().count(), 1, "register 截断后从空文件起写");
    assert!(raw.contains("本轮自己的事件"));
    assert!(!raw.contains("web_fetch"), "旧现场不混入本轮文件");
    // fold 清 pending + 删文件。
    assert!(j.fold(&sk));
    assert!(j.pending_for(&sk).is_none());
}

#[test]
fn test_consume_previous_cross_instance_simulates_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // 实例 1（崩溃前进程）：写完不折叠即丢弃（模拟硬杀）。
    let j1 = WipJournal::default();
    j1.register(root, "crash-sess");
    j1.append(
        "crash-sess",
        WipEvent::ToolEnd {
            ts: 1_700_000_000_000,
            call_id: "c9".into(),
            ok: false,
            dur_ms: 5,
            result: "被中断".into(),
        },
    );
    drop(j1);

    // 实例 2（重启后进程）：全新 WipJournal 消费盘上遗留现场。
    let j2 = WipJournal::default();
    assert!(
        j2.consume_previous(root, "crash-sess"),
        "跨实例从磁盘检出遗留现场"
    );
    let rendered = j2.pending_for("crash-sess").unwrap();
    assert!(rendered.contains("失败/中断"));

    // 无遗留文件的正常轮：消费静默 false 且清 stale pending。
    j2.consume_previous(root, "no-such-sess");
    assert!(j2.pending_for("no-such-sess").is_none());
    // 垃圾行（非 JSON）：解析失败被滤掉，全垃圾 = false 且不挂 pending。
    std::fs::create_dir_all(root.join("logs").join("wip")).unwrap();
    std::fs::write(
        root.join("logs").join("wip").join("garbage.jsonl"),
        "not json\n{broken\n",
    )
    .unwrap();
    assert!(!j2.consume_previous(root, "garbage"));
    assert!(j2.pending_for("garbage").is_none());
}

#[test]
fn test_consecutive_crash_scene_advances_not_regresses() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // turn N-1：崩溃前写了现场 A。
    let j = WipJournal::default();
    j.register(root, "cc");
    j.append(
        "cc",
        WipEvent::Text {
            ts: 1,
            text: "场景A".into(),
        },
    );
    drop(j);
    // turn N（重启后）：消费场景 A → 注册截断 → 写自己的事件 → 又崩。
    let j2 = WipJournal::default();
    assert!(j2.consume_previous(root, "cc"));
    assert!(j2.pending_for("cc").unwrap().contains("场景A"));
    j2.register(root, "cc");
    j2.append(
        "cc",
        WipEvent::Text {
            ts: 2,
            text: "场景B续跑工作".into(),
        },
    );
    drop(j2);
    // turn N+1（再次重启）：消费到的是**最新**现场 B（含续跑工作），
    // 信息不回退到 A。
    let j3 = WipJournal::default();
    assert!(j3.consume_previous(root, "cc"));
    let scene = j3.pending_for("cc").unwrap();
    assert!(scene.contains("场景B续跑工作"), "最新现场在场");
    assert!(!scene.contains("场景A"), "旧场景已被截断不回放");
}

#[test]
fn test_fold_clears_pending_too() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    j.register(root, "pf");
    j.append(
        "pf",
        WipEvent::Text {
            ts: 0,
            text: "中间叙述".into(),
        },
    );
    assert!(j.consume_previous(root, "pf"));
    // 同一轮内异常收尾：折叠连 pending 一起清（防跨轮幽灵注入）。
    assert!(j.fold("pf"));
    assert!(j.pending_for("pf").is_none());
}

#[test]
fn test_rotation_cap_keeps_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    j.register(root, "rot");
    for i in 0..(MAX_EVENTS + 50) {
        j.append(
            "rot",
            WipEvent::Text {
                ts: i as u64,
                text: format!("事件{i}"),
            },
        );
    }
    let raw = std::fs::read_to_string(root.join("logs").join("wip").join("rot.jsonl")).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    assert!(
        lines.len() <= MAX_EVENTS,
        "滚动上限：{} 行 > {}",
        lines.len(),
        MAX_EVENTS
    );
    // 保尾：最后一行是最晚事件、最早事件已被丢。
    assert!(
        lines
            .last()
            .unwrap()
            .contains(&format!("事件{}", MAX_EVENTS + 49)),
        "最后一行应为最新事件"
    );
    assert!(!lines[0].contains("事件0"), "最旧事件应已滚出");
}

#[test]
fn test_per_session_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    j.register(root, "sess/one:with-special");
    j.register(root, "sess-two");
    j.append(
        "sess/one:with-special",
        WipEvent::Text {
            ts: 0,
            text: "a".into(),
        },
    );
    j.append(
        "sess-two",
        WipEvent::Text {
            ts: 0,
            text: "b".into(),
        },
    );
    let wip_dir = root.join("logs").join("wip");
    let entries: Vec<_> = std::fs::read_dir(&wip_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries.len(), 2, "两会话两文件：{:?}", entries);
    // 特殊字符 key 被 sanitize 成安全文件名。
    assert!(entries.iter().all(|n| n.ends_with(".jsonl")));

    // 折叠其一不影响另一。
    assert!(j.fold("sess-two"));
    assert_eq!(j.live_count(), 1);
    let rest: Vec<_> = std::fs::read_dir(&wip_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(rest.len(), 1, "折叠后剩一文件");
}

#[test]
fn test_dotted_session_key_keeps_full_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    // 点号 key（email chat_id / IP 形态）：sanitize 白名单保留点号，文件名
    // 必须字面拼接扩展名——`with_extension` 会把最后一个点之后整段当扩展名
    // 替换（`chan_email_a.name_x.com` → `chan_email_a.jsonl`），同前缀点号
    // key 撞同一文件 = 现场跨会话串台。
    j.register(root, "chan:email:a.name@x.com");
    j.register(root, "chan:email:a.name@y.org");
    j.append(
        "chan:email:a.name@x.com",
        WipEvent::Text {
            ts: 0,
            text: "来自x".into(),
        },
    );
    j.append(
        "chan:email:a.name@y.org",
        WipEvent::Text {
            ts: 0,
            text: "来自y".into(),
        },
    );
    let wip_dir = root.join("logs").join("wip");
    let entries: Vec<_> = std::fs::read_dir(&wip_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries.len(), 2, "两个点号 key 必须两个文件：{:?}", entries);
    let fx = wip_dir.join("chan_email_a.name_x.com.jsonl");
    let fy = wip_dir.join("chan_email_a.name_y.org.jsonl");
    assert!(fx.exists(), "点号 key 全名保留：{:?}", entries);
    assert!(fy.exists(), "点号 key 全名保留：{:?}", entries);
    let raw_x = std::fs::read_to_string(&fx).unwrap();
    assert!(raw_x.contains("来自x"));
    assert!(!raw_x.contains("来自y"), "x/y 现场不得串台");
    assert!(j.fold("chan:email:a.name@x.com"));
    assert!(!fx.exists(), "fold 删全名文件");
    assert!(fy.exists(), "fold 其一不影响另一");
}

#[test]
fn test_empty_session_key_full_noop() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    assert!(!j.consume_previous(root, ""));
    j.register(root, "");
    j.append(
        "",
        WipEvent::Text {
            ts: 0,
            text: "x".into(),
        },
    );
    assert!(!j.fold(""));
    assert!(j.pending_for("").is_none());
    assert_eq!(j.live_count(), 0);
    assert!(!root.join("logs").exists(), "空 key 不应创建任何目录");
}

#[test]
fn test_wip_event_serde_round_trip() {
    let events = vec![
        WipEvent::ToolStart {
            ts: 1,
            call_id: "c".into(),
            tool: "exec".into(),
            args: "ls -la".into(),
        },
        WipEvent::ToolEnd {
            ts: 2,
            call_id: "c".into(),
            ok: false,
            dur_ms: 7,
            result: "timeout".into(),
        },
        WipEvent::Text {
            ts: 3,
            text: "叙述".into(),
        },
    ];
    for e in events {
        let line = serde_json::to_string(&e).unwrap();
        assert!(line.contains(r#""t":"#), "判别字段 t 在场：{line}");
        let back: WipEvent = serde_json::from_str(&line).unwrap();
        assert_eq!(back.ts_ms(), e.ts_ms());
    }
    // 判别字面钉住（磁盘格式契约）。
    let s = serde_json::to_string(&WipEvent::Text {
        ts: 0,
        text: String::new(),
    })
    .unwrap();
    assert!(s.contains(r#""t":"text""#));
}

/// BUG-20261124-045：fold/register/压缩三处文件删除走 fsutil 韧性包装——
/// 裸单发 remove_file 被 AV/索引器瞬时句柄击败时静默残留**完整已完成
/// turn 现场**，下一轮 consume_previous 把它误当中断现场注入（正常收尾
/// 被报成「turn 中途被打断」）。本锁确定性构造瞬时句柄：主线程先持有
/// 文件句柄（share_mode 只给 FILE_SHARE_READ，不给 DELETE → remove_file
/// Sharing violation 必败），200ms 后释放——窗口落进韧性包装的退避重试
/// 窗（80ms 递增 ×10，总窗 ~4.4s），fold 必须在窗口内删掉文件。裸单发
/// 形态（修复前）第一次失败后不重试，文件必残留 → 测试红。
#[cfg(windows)]
#[test]
fn test_fold_deletion_survives_transient_handle() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    j.register(root, "h-lock");
    j.append(
        "h-lock",
        WipEvent::Text {
            ts: 0,
            text: "已完成现场".into(),
        },
    );
    let path = root.join("logs").join("wip").join("h-lock.jsonl");
    assert!(path.exists());

    // 先锁住再 fold（确定性）：FILE_SHARE_READ(1) 不含 WRITE(2)/DELETE(4)，
    // remove_file 拿不到 DELETE access → ERROR_SHARING_VIOLATION（fsutil
    // 注释列举的 32 号形态）。
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(lock);
    });

    // fold 语义不变：摘注册表 + 清 pending + 返回 true（删除是附属动作，
    // 韧性包装在内部重试 + 耗尽 warn 留痕，不反向影响 fold 契约）。
    assert!(j.fold("h-lock"), "fold 语义不受删除重试影响");
    assert!(
        !path.exists(),
        "瞬时句柄窗口（200ms < 4.4s 重试窗）内必须重试删除成功——裸单发必残留旧现场"
    );
    assert_eq!(j.live_count(), 0);
    assert!(j.pending_for("h-lock").is_none());
    releaser.join().unwrap();
}

/// BUG-20261124-046：turn 装配点（loop/turn.rs）经 spawn_blocking 驱动
/// consume/register/fold——fsutil 同步版韧性包装的 thread::sleep 退避不得
/// 占 async worker 线程。本锁钉住 spawn_blocking 包装路径下的消费/截断/
/// 折叠语义与直接调用完全一致。
#[tokio::test]
async fn test_spawn_blocking_assembly_preserves_semantics() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    // 上轮崩溃现场：写入后弃实例（硬杀模拟）。
    let j = WipJournal::default();
    j.register(&root, "sb");
    j.append(
        "sb",
        WipEvent::Text {
            ts: 1,
            text: "遗留现场".into(),
        },
    );
    drop(j);

    // 新 turn 装配（turn.rs 同款两步闭包）：spawn_blocking 消费+注册。
    let j2 = WipJournal::default();
    {
        let j = j2.clone();
        let r = root.clone();
        let _ = tokio::task::spawn_blocking(move || {
            j.consume_previous(&r, "sb");
            j.register(&r, "sb");
        })
        .await;
    }
    let rendered = j2
        .pending_for("sb")
        .expect("spawn_blocking 消费现场进 pending");
    assert!(rendered.contains("遗留现场"));
    j2.append(
        "sb",
        WipEvent::Text {
            ts: 2,
            text: "本轮事件".into(),
        },
    );
    let raw = std::fs::read_to_string(root.join("logs").join("wip").join("sb.jsonl")).unwrap();
    assert_eq!(raw.lines().count(), 1, "截断语义经 spawn_blocking 不变");
    assert!(raw.contains("本轮事件"));
    assert!(!raw.contains("遗留现场"), "旧现场不混入");

    // 折叠同款包装：文件删除生效。
    {
        let j = j2.clone();
        let _ = tokio::task::spawn_blocking(move || j.fold("sb")).await;
    }
    assert!(
        !root.join("logs").join("wip").join("sb.jsonl").exists(),
        "折叠删除经 spawn_blocking 生效"
    );
    assert!(j2.pending_for("sb").is_none());
}

#[test]
fn test_render_injection_section_contract() {
    let text = render_injection_section("[12:00:00] 调用工具 exec，参数：ls");
    assert!(text.contains("中断现场恢复"));
    assert!(text.contains("Interrupted Turn Scene"));
    assert!(text.contains("调用工具 exec"), "事件原文在场");
    assert!(text.contains("一次性注入"), "一次性语义向模型声明");
    assert!(text.contains("不是行动指令"), "事实记录非指令防注入放大");
}

/// BUG-20261123-015：撕裂尾不毒化恢复现场——wip jsonl 尾行多字节截半
/// （断电残留）时，旧读法 read_to_string 整文件 Err → consume_previous
/// 返回 false → 上一轮恢复材料全部静默丢弃。修复后坏尾行 parse 失败
/// 跳过，前缀事件照常进 pending 注入表。
#[test]
fn test_consume_previous_torn_tail_preserves_prefix() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let j = WipJournal::default();
    j.register(root, "s-torn");
    j.append(
        "s-torn",
        WipEvent::ToolStart {
            ts: 1,
            call_id: "c1".into(),
            tool: "exec".into(),
            args: "ls".into(),
        },
    );
    j.append(
        "s-torn",
        WipEvent::Text {
            ts: 2,
            text: "正在查看".into(),
        },
    );
    // 模拟断电撕裂：「看」(E7 9C 8B) 截半只留首字节，无换行。
    let path = root.join("logs").join("wip").join("s-torn.jsonl");
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    f.write_all(&[0xE7]).unwrap();
    drop(f);

    assert!(
        j.consume_previous(root, "s-torn"),
        "撕裂尾不得丢弃前缀现场（修复前整文件 Err → false）"
    );
    let rendered = j.pending_for("s-torn").expect("pending 已挂表");
    assert!(rendered.contains("exec"), "前缀工具事件保全");
    assert!(rendered.contains("正在查看"), "前缀文本事件保全");
}

/// BUG-20261208-077：`WipEvent::render_line` 此前将毫秒 `ts_ms()` 当秒传给
/// `chrono::Local.timestamp_opt(secs, 0)`，对所有真实 13 位 epoch 毫秒溢出
/// 退化为 `[ts=...]`（更小数值则时间错位 1000 倍）。修复后走
/// `timestamp_millis_opt`，输出准确本地 `[HH:MM:SS]`。
#[test]
fn bug_20261208_077_render_line_parses_epoch_millis_not_seconds() {
    use chrono::TimeZone;
    let ts_ms: u64 = 1_700_000_000_000; // 2023-11-14T22:13:20Z（13 位真实毫秒）
    let expected_hms = chrono::Local
        .timestamp_millis_opt(ts_ms as i64)
        .single()
        .expect("valid local millis")
        .format("%H:%M:%S")
        .to_string();

    let ev = WipEvent::ToolStart {
        ts: ts_ms,
        call_id: "c1".into(),
        tool: "read_file".into(),
        args: r#"{"path":"a.rs"}"#.into(),
    };
    let line = ev.render_line();
    assert!(
        line.starts_with(&format!("[{expected_hms}] ")),
        "13 位毫秒应渲染为准确本地 [HH:MM:SS]（修复前退化为 [ts={ts_ms}]）: got {line}"
    );
    assert!(!line.contains("ts="), "不得退化回 ts= 兜底串: {line}");

    // 红证对照：现时 WipEvent::now_ms() 经完整 write→consume_previous 链路同样准确渲染。
    let tmp = tempfile::tempdir().unwrap();
    let j = WipJournal::default();
    let now_ts = WipEvent::now_ms();
    let expected_now = chrono::Local
        .timestamp_millis_opt(now_ts as i64)
        .single()
        .expect("valid now millis")
        .format("%H:%M:%S")
        .to_string();
    j.register(tmp.path(), "s-ts");
    j.append(
        "s-ts",
        WipEvent::Text {
            ts: now_ts,
            text: "检查进展".into(),
        },
    );
    assert!(j.consume_previous(tmp.path(), "s-ts"));
    let pending = j.pending_for("s-ts").expect("pending");
    assert!(
        pending.contains(&format!("[{expected_now}] 输出文本：检查进展")),
        "真实 now_ms() 端到端应渲染正确本地时钟: {pending}"
    );
}
