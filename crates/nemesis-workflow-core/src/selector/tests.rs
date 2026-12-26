//! B3.3 选择器矩阵（fake 驱动确定性测试）：准入判定 / 角色归一 / 授予
//! 标签合并 / 匹配排序（词表内外角色、大小写归一回归、file: 锚点清空）/
//! 耗时次级重排（真实完结派发样本驱动）/ 兜底三档 + 钉住 + 能力与后端
//! 不松弛 / 匹配失败明细逐硬条件镜像 / 自动派发双闸。
//!
//! 排序断言纪律：`rank_peers` 的同分 tie-break 归 nemesis-board 自己的
//! 测试域——本模块对多存活候选只用**成员断言**（含谁/不含谁），对唯一
//! 存活候选才用全序断言；耗时重排用 `duration_weighted_candidates` 直驱
//! （排序输入手工给），不依赖 rank 顺序。耗时样本走真实 store 完结派发
//! 链（insert_dispatch → 真实墙钟 sleep → finish_dispatch），秒级差异
//! 足够宽（2s vs 4s）不踩时钟粒度。required_* 派发需求字段是建期字段
//! （store 无 update 面）——每个需求形态独立建单。本模块不写 plan 进程
//! 级全局，无 b32- 键纪律约束。

use std::sync::Arc;
use std::time::Duration;

use nemesis_board::PeerCandidate;
use nemesis_board::models::NewIssue;
use nemesis_board::models::dispatch_state;
use nemesis_board::store::BoardStore;
use nemesis_config::DispatchFallbackMode;

use super::{
    duration_weighted_candidates, inflight_full, match_failure_detail, merge_granted_tags,
    normalize_dispatch_role, pick_fallback_target, pick_target_by_matcher,
    rank_dispatch_candidates, should_auto_dispatch,
};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-seltest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("b33-test")
}

fn cand(id: &str, name: &str, role: &str, tags: &[&str]) -> PeerCandidate {
    PeerCandidate {
        id: id.into(),
        name: name.into(),
        role: role.into(),
        tags: tags.iter().map(|s| s.to_string()).collect(),
        capabilities: vec![],
        professions: vec![],
        tier: None,
        runtime_backend: None,
    }
}

/// required_* 派发需求是建期字段——按形态直接建单。
fn issue_with(store: &BoardStore, title: &str, req: NewIssue) -> nemesis_board::Issue {
    let new = NewIssue {
        title: title.into(),
        ..req
    };
    store.create_issue(new).expect("create issue")
}

fn plain_issue(store: &BoardStore, title: &str) -> nemesis_board::Issue {
    issue_with(store, title, NewIssue::default())
}

/// BoardFlagConfig 无 Default derive（字段多子结构）——serde 空对象出
/// 全默认（dispatch_fallback 缺省键 = Role），再覆盖目标字段。
fn board_cfg(
    mode: DispatchFallbackMode,
    target: Option<&str>,
    auto_dispatch: bool,
) -> nemesis_config::BoardFlagConfig {
    let mut cfg: nemesis_config::BoardFlagConfig =
        serde_json::from_str("{}").expect("default board cfg");
    cfg.dispatch_fallback = mode;
    cfg.dispatch_fallback_target = target.map(str::to_string);
    cfg.auto_dispatch = auto_dispatch;
    cfg
}

// ---------------------------------------------------------------------------
// 纯函数面：准入判定 + 角色归一 + 自动派发双闸
// ---------------------------------------------------------------------------

#[test]
fn 纯函数_准入判定_角色归一_自动派发双闸() {
    // inflight_full：上限 0 = 关闭；缺席目标按 0；达限/超限 = 满。
    let mut load = std::collections::HashMap::new();
    load.insert("w1".to_string(), 2usize);
    assert!(!inflight_full(&load, "w1", 0), "上限 0 = 准入关闭");
    assert!(!inflight_full(&load, "ghost", 2), "缺席目标在途按 0");
    assert!(!inflight_full(&load, "w1", 3), "未达限不满");
    assert!(inflight_full(&load, "w1", 2), "达限即满");
    assert!(inflight_full(&load, "w1", 1), "超限必满");

    // normalize_dispatch_role：词表内（大小写不敏感）保角色小写返回；
    // 词表外非空词转标签追加；空/None 只透传 tags。
    let tags = vec!["rust".to_string()];
    let (role, t) = normalize_dispatch_role(Some("worker"), &tags);
    assert_eq!(role.as_deref(), Some("worker"));
    assert_eq!(t, tags);
    let (role, t) = normalize_dispatch_role(Some("COORDINATOR"), &tags);
    assert_eq!(role.as_deref(), Some("coordinator"), "词表内大写不误转标签");
    assert_eq!(t, tags);
    let (role, t) = normalize_dispatch_role(Some("qa"), &tags);
    assert_eq!(role, None, "词表外角色词转标签语义");
    assert_eq!(t, vec!["rust".to_string(), "qa".to_string()], "追加在尾部");
    let (role, t) = normalize_dispatch_role(Some("  "), &tags);
    assert_eq!(role, None);
    assert_eq!(t, tags);
    let (role, t) = normalize_dispatch_role(None, &tags);
    assert_eq!(role, None);
    assert_eq!(t, tags);

    // should_auto_dispatch：开关 ∧ 指派对象是 worker（双闸缺一不可）。
    assert!(!should_auto_dispatch(
        None,
        Some(nemesis_board::AssignmentType::Worker)
    ));
    assert!(!should_auto_dispatch(
        Some(&board_cfg(DispatchFallbackMode::Role, None, false)),
        Some(nemesis_board::AssignmentType::Worker)
    ));
    assert!(should_auto_dispatch(
        Some(&board_cfg(DispatchFallbackMode::Role, None, true)),
        Some(nemesis_board::AssignmentType::Worker)
    ));
    assert!(!should_auto_dispatch(
        Some(&board_cfg(DispatchFallbackMode::Role, None, true)),
        Some(nemesis_board::AssignmentType::ManagerSelf)
    ));
    assert!(!should_auto_dispatch(
        Some(&board_cfg(DispatchFallbackMode::Role, None, true)),
        None
    ));
}

// ---------------------------------------------------------------------------
// 授予标签合并
// ---------------------------------------------------------------------------

#[test]
fn 授予标签合并_补缺_大小写去重() {
    let store = open_store("granted-tags");

    // n2 无自报标签 → 授予 docker 补缺；n1 已有 rust（授予大小写不同形）
    // → merge 侧 eq_ignore_ascii_case 去重不重复追加。
    store
        .grant_tags_to_node("n2", &["docker".to_string()])
        .expect("grant n2");
    store
        .grant_tags_to_node("n1", &["RUST".to_string()])
        .expect("grant n1 case-variant");

    let merged = merge_granted_tags(
        &store,
        vec![
            cand("n1", "Node-1", "worker", &["rust"]),
            cand("n2", "Node-2", "worker", &[]),
        ],
    );
    let m1 = merged.iter().find(|c| c.id == "n1").unwrap();
    assert_eq!(
        m1.tags,
        vec!["rust".to_string()],
        "已有标签（eq_ignore_ascii_case）不得重复追加"
    );
    let m2 = merged.iter().find(|c| c.id == "n2").unwrap();
    assert_eq!(m2.tags, vec!["docker".to_string()], "无自报标签由授予补齐");

    // 未授予节点：原样透传。
    let untouched = merge_granted_tags(&store, vec![cand("n3", "Node-3", "worker", &["go"])]);
    assert_eq!(untouched[0].tags, vec!["go".to_string()]);
}

// ---------------------------------------------------------------------------
// 匹配排序：词表内外角色 / 大小写归一回归 / file: 锚点清空 / 单候选直取
// ---------------------------------------------------------------------------

#[test]
fn 匹配排序_词表内外角色_大小写归一_文件锚点清空() {
    let store = open_store("rank");
    let pool = vec![
        cand("w", "W", "worker", &[]),
        cand("c", "C", "coordinator", &[]),
    ];

    // 词表内角色：精确命中，coordinator 排除。
    let issue = issue_with(
        &store,
        "worker单",
        NewIssue {
            required_role: Some("worker".into()),
            ..Default::default()
        },
    );
    let ranked = rank_dispatch_candidates(&store, &pool, &issue);
    assert_eq!(ranked, vec!["w".to_string()], "role 精确命中唯一存活");

    // BUG-20261120-042 回归：词表内大写（"WORKER"）归一小写后仍按角色
    // 语义匹配，不得误转标签导致全灭。
    let issue_upper = issue_with(
        &store,
        "大写角色单",
        NewIssue {
            required_role: Some("WORKER".into()),
            ..Default::default()
        },
    );
    let ranked = rank_dispatch_candidates(&store, &pool, &issue_upper);
    assert_eq!(ranked, vec!["w".to_string()], "大写词表角色仍按角色匹配");

    // 词表外角色（qa）：转标签语义——带 qa 标签者（含 coordinator）入围，
    // 不带者出局（不再按 role 闸）。
    let issue_qa = issue_with(
        &store,
        "qa单",
        NewIssue {
            required_role: Some("qa".into()),
            ..Default::default()
        },
    );
    let ranked = rank_dispatch_candidates(
        &store,
        &[
            cand("w-notag", "W0", "worker", &[]),
            cand("w-qa", "W1", "worker", &["qa"]),
            cand("c-qa", "C1", "coordinator", &["qa"]),
        ],
        &issue_qa,
    );
    assert!(
        ranked.contains(&"w-qa".to_string()) && ranked.contains(&"c-qa".to_string()),
        "qa 标签持有者（含 coordinator）应入围：{ranked:?}"
    );
    assert!(
        !ranked.contains(&"w-notag".to_string()),
        "无 qa 标签者出局（角色词已转标签硬条件）：{ranked:?}"
    );

    // file: 锚点拓扑约束：候选池再满也整体清空（决策面统一谓词）。
    let anchored = issue_with(
        &store,
        "锚点单",
        NewIssue {
            acceptance_criteria: Some("[CHECK] file:reports/out.md exists".into()),
            ..Default::default()
        },
    );
    let ranked = rank_dispatch_candidates(&store, &pool, &anchored);
    assert!(ranked.is_empty(), "file: 锚点单候选必须整体清空");
    assert_eq!(
        pick_target_by_matcher(&store, &[cand("w", "W", "worker", &[])], &anchored),
        None,
        "锚点单选节点必须 None"
    );

    // 单候选直取（duration 单候选直通分支同路验证）。
    let plain = plain_issue(&store, "单候选单");
    assert_eq!(
        pick_target_by_matcher(&store, &[cand("only", "Only", "worker", &[])], &plain),
        Some("only".to_string())
    );
}

// ---------------------------------------------------------------------------
// 耗时次级重排：真实完结派发样本驱动（快 worker 中位数 2s < 慢 4s）
// ---------------------------------------------------------------------------

#[test]
fn 耗时次级重排_样本驱动换序_无样本原序_单候选直通() {
    let store = open_store("duration");

    // 无样本：原序返回（零干预红线）；单候选直通。
    let probe_issue = issue_with(
        &store,
        "重排探针",
        NewIssue {
            required_profession: Some("dev".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        duration_weighted_candidates(&store, &probe_issue, vec!["a".into(), "b".into()]),
        vec!["a".to_string(), "b".to_string()]
    );
    assert_eq!(
        duration_weighted_candidates(&store, &probe_issue, vec!["solo".into()]),
        vec!["solo".to_string()]
    );

    // 真实样本：6 单（同职能 dev）同时落 dispatched 行；fast 组 2s 后
    // 完结（时长≈2s），slow 组再 2s 后完结（时长≈4s）——每 worker 3 样本
    // ≥ MIN_WORKER_SAMPLES，走各自滑窗中位数。
    let mut fast_tasks = Vec::new();
    let mut slow_tasks = Vec::new();
    for k in 0..3 {
        let i = issue_with(
            &store,
            &format!("fast#{k}"),
            NewIssue {
                required_profession: Some("dev".into()),
                ..Default::default()
            },
        );
        let t = format!("t-fast-{k}");
        store
            .insert_dispatch(&t, i.id, "w-fast", &actor())
            .expect("insert fast");
        fast_tasks.push(t);
        let i = issue_with(
            &store,
            &format!("slow#{k}"),
            NewIssue {
                required_profession: Some("dev".into()),
                ..Default::default()
            },
        );
        let t = format!("t-slow-{k}");
        store
            .insert_dispatch(&t, i.id, "w-slow", &actor())
            .expect("insert slow");
        slow_tasks.push(t);
    }
    std::thread::sleep(Duration::from_millis(2100));
    for t in &fast_tasks {
        assert!(
            store
                .finish_dispatch(t, dispatch_state::DONE)
                .expect("finish fast"),
            "fast 行首次终结必须成功"
        );
    }
    std::thread::sleep(Duration::from_millis(2100));
    for t in &slow_tasks {
        assert!(
            store
                .finish_dispatch(t, dispatch_state::DONE)
                .expect("finish slow"),
            "slow 行首次终结必须成功"
        );
    }

    // 样本落库 sanity：6 条正时长样本（completed > dispatched）。
    let samples = store
        .recent_completed_dispatch_durations(64)
        .expect("samples");
    assert_eq!(samples.len(), 6, "6 条完结派发 = 6 条样本");
    assert!(
        samples.iter().all(|s| s.duration_secs > 0),
        "正时长才进预测面：{samples:?}"
    );

    // 换序断言：慢者在前、快者在后 → 重排后快者居首（同职能类别键）。
    let ranked =
        duration_weighted_candidates(&store, &probe_issue, vec!["w-slow".into(), "w-fast".into()]);
    assert_eq!(
        ranked,
        vec!["w-fast".to_string(), "w-slow".to_string()],
        "预测耗时升序重排（fast 中位数 2s < slow 4s）"
    );
}

// ---------------------------------------------------------------------------
// 兜底目标：三档 / 钉住 / 拓扑闸 / 能力与后端不松弛
// ---------------------------------------------------------------------------

#[test]
fn 兜底目标_三档_钉住_拓扑闸_能力后端不松弛() {
    let store = open_store("fallback");
    let issue = plain_issue(&store, "兜底单");

    // cfg 缺席 / Off 档 / 空候选池 → 全部诚实停车。
    assert_eq!(
        pick_fallback_target(None, &store, &[cand("w", "W", "worker", &[])], &issue),
        None
    );
    assert_eq!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Off, None, false)),
            &store,
            &[cand("w", "W", "worker", &[])],
            &issue
        ),
        None,
        "Off 档 = 不兜底"
    );
    assert_eq!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Role, None, false)),
            &store,
            &[],
            &issue
        ),
        None,
        "空候选池 = 兜底造不出客户端"
    );

    // file: 锚点拓扑闸：兜底候选全是远端节点，直接 None 走停车路径。
    let anchored = issue_with(
        &store,
        "锚点兜底单",
        NewIssue {
            acceptance_criteria: Some("[CHECK] file:reports/out.md exists".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Full, None, false)),
            &store,
            &[cand("w", "W", "worker", &[])],
            &anchored
        ),
        None,
        "file: 锚点单不参与远端兜底"
    );

    // 钉住目标：name 大小写不敏感命中 / id 命中 / 钉住不在线诚实停车。
    let pool = vec![cand("node-b1", "Node-B1", "worker", &[])];
    let pinned = board_cfg(DispatchFallbackMode::Role, Some("NODE-b1"), false);
    assert_eq!(
        pick_fallback_target(Some(&pinned), &store, &pool, &issue),
        Some(("node-b1".to_string(), "指定兜底节点")),
        "钉住按 name 大小写不敏感"
    );
    let pinned_by_id = board_cfg(DispatchFallbackMode::Role, Some("NODE-B1"), false);
    assert_eq!(
        pick_fallback_target(Some(&pinned_by_id), &store, &pool, &issue),
        Some(("node-b1".to_string(), "指定兜底节点")),
        "钉住按 id 命中"
    );
    let pinned_ghost = board_cfg(DispatchFallbackMode::Role, Some("ghost"), false);
    assert_eq!(
        pick_fallback_target(Some(&pinned_ghost), &store, &pool, &issue),
        None,
        "钉住目标不在线 = 停车不悄悄换人"
    );

    // Role 档松弛阶梯 ②（无职能 → 保角色丢标签）：标签缺者兜底承接。
    let tag_issue = issue_with(
        &store,
        "带标签单",
        NewIssue {
            required_role: Some("worker".into()),
            required_tags: vec!["native".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Role, None, false)),
            &store,
            &[cand("w2", "W2", "worker", &[])],
            &tag_issue
        )
        .map(|(id, label)| (id, label.contains("保角色松弛"))),
        Some(("w2".to_string(), true)),
        "Role 档 ② 保角色丢标签承接"
    );

    // Role 档止步于角色纪律（④ 不开）：coordinator 需求遇 worker 池
    // → None；Full 档 ④ 全松弛放行（角色也放开）。
    let coord_issue = issue_with(
        &store,
        "协调单",
        NewIssue {
            required_role: Some("coordinator".into()),
            required_tags: vec!["x".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Role, None, false)),
            &store,
            &[cand("w3", "W3", "worker", &[])],
            &coord_issue
        ),
        None,
        "Role 档角色纪律保留（worker 不得接 coordinator）"
    );
    assert!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Full, None, false)),
            &store,
            &[cand("w3", "W3", "worker", &[])],
            &coord_issue
        )
        .is_some_and(|(_, label)| label.contains("全松弛")),
        "Full 档 ④ 全松弛放行"
    );

    // 能力硬条件不参与松弛：全档（含 Full）无能力者不可承接。
    let cap_issue = issue_with(
        &store,
        "能力单",
        NewIssue {
            required_capabilities: vec!["docker".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Full, None, false)),
            &store,
            &[cand("w4", "W4", "worker", &[])],
            &cap_issue
        ),
        None,
        "能力是环境事实，松弛各级原样携带"
    );

    // backend 硬条件 fail-closed 不参与松弛：未宣告 = 全档排除；
    // 宣告同值 = 承接。
    let backend_issue = issue_with(
        &store,
        "后端单",
        NewIssue {
            required_backend: Some("vm".into()),
            ..Default::default()
        },
    );
    let mut no_backend = cand("w5", "W5", "worker", &[]);
    assert_eq!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Full, None, false)),
            &store,
            &[no_backend.clone()],
            &backend_issue
        ),
        None,
        "backend 闸 fail-closed：节点未宣告 = 排除"
    );
    no_backend.runtime_backend = Some("vm".into());
    assert!(
        pick_fallback_target(
            Some(&board_cfg(DispatchFallbackMode::Role, None, false)),
            &store,
            &[no_backend],
            &backend_issue
        )
        .is_some(),
        "宣告同值 backend 承接"
    );
}

/// 修复6 回归钉：required_backend=None/空（未设闸）时**不查** backend 宣告
/// ——未宣告 runtime_backend 的节点不因闸缺席而排除（None = 闸不存在，
/// fail-closed 只对在闸需求生效）。归一后 process 单永不带闸（parse/confirm
/// 已归一空串），本钉保障「未设闸 = 宣告无关」这一步不再回退。
#[test]
fn 无后端需求不查backend宣告() {
    let store = open_store("no-backend-need");
    let plain = plain_issue(&store, "无需求单");
    // cand() 助手自带 runtime_backend=None——未宣告节点对无需求单必须 ✓。
    let detail = match_failure_detail(&plain, &[cand("w", "W", "worker", &[])]);
    assert!(
        detail.contains('✓') && !detail.contains("缺:"),
        "无后端需求时未宣告 backend 不得成为缺口：{detail}"
    );
}

// ---------------------------------------------------------------------------
// 匹配失败明细：逐硬条件镜像（与 rank_peers 判定面同构）
// ---------------------------------------------------------------------------

#[test]
fn 匹配失败明细_逐硬条件镜像_全中简报_空池_文件锚点() {
    let store = open_store("detail");

    // file: 锚点镜像文案（不得伪装「无在线候选」误导诊断）。
    let anchored = issue_with(
        &store,
        "锚点明细单",
        NewIssue {
            acceptance_criteria: Some("[CHECK] file:reports/out.md exists".into()),
            ..Default::default()
        },
    );
    let detail = match_failure_detail(&anchored, &[cand("w", "W", "worker", &[])]);
    assert!(detail.contains("file: 类锚点"), "{detail}");
    assert!(detail.contains("拓扑约束"), "{detail}");

    // 空候选池。
    let plain = plain_issue(&store, "明细单");
    assert_eq!(match_failure_detail(&plain, &[]), "无在线候选节点");

    // 全缺口候选：六硬条件逐项在停车评论里可见（backend 未宣告 =
    // fail-closed 镜像特别注记）。
    let demanding = issue_with(
        &store,
        "高需求单",
        NewIssue {
            required_role: Some("worker".into()),
            required_tags: vec!["rust-tag".into()],
            required_profession: Some("dev:cpp".into()),
            required_capabilities: vec!["docker".into()],
            required_backend: Some("vm".into()),
            ..Default::default()
        },
    );
    let poor = PeerCandidate {
        id: "poor".into(),
        name: "Poor".into(),
        role: "coordinator".into(),
        tags: vec!["other".into()],
        capabilities: vec![],
        professions: vec![],
        tier: Some("mini".into()),
        runtime_backend: None,
    };
    let detail = match_failure_detail(&demanding, &[poor]);
    assert!(detail.starts_with('✗'), "有缺口必须 ✗ 开头：{detail}");
    assert!(detail.contains("Poor"), "{detail}");
    assert!(detail.contains("role≠worker"), "{detail}");
    assert!(detail.contains("标签交集为空"), "{detail}");
    assert!(detail.contains("未宣告职能 dev:cpp"), "{detail}");
    assert!(
        detail.contains("档位 mini 低于门槛 big"),
        "tier 闸差值可见：{detail}"
    );
    assert!(detail.contains("缺能力 docker"), "{detail}");
    assert!(
        detail.contains("未宣告 backend") && detail.contains("fail-closed"),
        "backend fail-closed 镜像注记：{detail}"
    );

    // tier 未知 fail-open：未宣告档位不算缺口（职能已宣告同值仍可 ✓）。
    let suited = PeerCandidate {
        id: "suited".into(),
        name: "Suited".into(),
        role: "worker".into(),
        tags: vec!["rust-tag".into()],
        capabilities: vec!["docker".into()],
        professions: vec!["dev:cpp".into()],
        tier: None,
        runtime_backend: Some("vm".into()),
    };
    let detail = match_failure_detail(&demanding, &[suited]);
    assert!(detail.starts_with('✓'), "全命中必须 ✓：{detail}");
    assert!(!detail.contains("缺:"), "全命中无缺口段：{detail}");
    assert!(
        !detail.contains("低于门槛"),
        "tier None = fail-open 不报档位缺口：{detail}"
    );
}

/// BUG-20261226-049 回归锁：标签面与 rank_peers 硬条件 2 同构（交集非空）
/// ——部分命中 = 决策面过闸，明细不得报缺/标 ✗；零交集 = 真实阻断才单行报缺。
#[test]
fn 匹配失败明细_标签交集语义同构() {
    let store = open_store("detail-tag-intersection");
    let issue = issue_with(
        &store,
        "标签交集单",
        NewIssue {
            required_tags: vec!["rust".into(), "web".into()],
            ..Default::default()
        },
    );
    // 部分命中（仅有 rust）：决策面放行，明细必须 ✓ 且无缺口段。
    let detail = match_failure_detail(&issue, &[cand("w", "W", "worker", &["rust"])]);
    assert!(
        detail.starts_with('✓'),
        "部分命中=决策面过闸，明细不得标缺：{detail}"
    );
    assert!(!detail.contains("标签交集为空"), "{detail}");
    // 零交集（仅有 db）：真实阻断，单行报全需求与候选实有。
    let detail = match_failure_detail(&issue, &[cand("w", "W", "worker", &["db"])]);
    assert!(detail.starts_with('✗'), "{detail}");
    assert!(detail.contains("标签交集为空"), "{detail}");
    assert!(detail.contains("rust/web"), "报全需求：{detail}");
    assert!(detail.contains("仅有 db"), "报候选实有：{detail}");
}
