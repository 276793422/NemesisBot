//! 模型序列化 / 枚举解析测试。

use super::*;

#[test]
fn test_issue_status_serde_snake_case() {
    assert_eq!(
        serde_json::to_string(&IssueStatus::InProgress).unwrap(),
        "\"in_progress\""
    );
    assert_eq!(
        serde_json::to_string(&IssueStatus::Backlog).unwrap(),
        "\"backlog\""
    );
    let de: IssueStatus = serde_json::from_str("\"in_review\"").unwrap();
    assert_eq!(de, IssueStatus::InReview);
}

#[test]
fn test_issue_status_str_roundtrip() {
    let all = [
        IssueStatus::Backlog,
        IssueStatus::Todo,
        IssueStatus::InProgress,
        IssueStatus::InReview,
        IssueStatus::Done,
        IssueStatus::Blocked,
        IssueStatus::Cancelled,
    ];
    for s in all {
        assert_eq!(IssueStatus::from_str(s.as_str()), Some(s), "{s}");
        assert_eq!(s.to_string(), s.as_str());
    }
    assert_eq!(IssueStatus::from_str("unknown"), None);
}

#[test]
fn test_comment_type_serde_and_str() {
    assert_eq!(
        serde_json::to_string(&CommentType::StatusChange).unwrap(),
        "\"status_change\""
    );
    let de: CommentType = serde_json::from_str("\"system\"").unwrap();
    assert_eq!(de, CommentType::System);
    assert_eq!(CommentType::from_str("comment"), Some(CommentType::Comment));
    assert_eq!(CommentType::from_str("bogus"), None);
}

#[test]
fn test_input_defaults() {
    let ni = NewIssue::default();
    assert_eq!(ni.priority, priority::MEDIUM);
    assert_eq!(ni.creator.kind, "admin");
    assert!(ni.title.is_empty());
    assert!(ni.assignee.is_none());
    assert!(!ni.milestone);

    let filter = IssueFilter::default();
    assert!(filter.status.is_none());
    assert!(filter.query.is_none());

    let patch = IssuePatch::default();
    assert!(patch.title.is_none());
    assert!(patch.priority.is_none());
    assert!(patch.parent_issue_id.is_none());
}

#[test]
fn test_issue_serde_roundtrip() {
    let issue = Issue {
        id: 7,
        number: "NB-7".into(),
        title: "标题".into(),
        description: String::new(),
        status: IssueStatus::InProgress,
        priority: priority::HIGH,
        assignee: Some(crate::assignment::AssignmentType::Worker),
        assignee_id: Some("node-b".into()),
        creator: crate::assignment::Actor::admin("admin"),
        parent_issue_id: None,
        project_id: Some(1),
        due_date: Some(1_800_000_000),
        position: 7,
        acceptance_criteria: Some("- [ ] 全绿".into()),
        origin: Some(TaskOrigin {
            origin_type: "autopilot".into(),
            origin_id: "cron-1".into(),
            origin_meta: Default::default(),
        }),
        required_role: Some("worker".into()),
        required_tags: vec!["rust".into()],
        required_profession: Some("dev:cpp".into()),
        required_backend: Some("vm".into()),
        required_capabilities: vec!["chrome".into()],
        requires_evidence: true,
        hidden: false,
        quality: "experience".into(),
        unattended: Some(false),
        milestone: true,
        execution: Some(ExecutionTier::Cluster),
        created_at: 1_756_000_000,
        updated_at: 1_756_500_000,
    };
    let json = serde_json::to_string(&issue).unwrap();
    let back: Issue = serde_json::from_str(&json).unwrap();
    assert_eq!(back.number, "NB-7");
    assert_eq!(back.status, IssueStatus::InProgress);
    assert_eq!(back.origin.as_ref().unwrap().origin_type, "autopilot");
    assert!(back.milestone);
    // 执行团队档序列化保真（v29）：snake_case + round-trip。
    assert_eq!(back.execution, Some(ExecutionTier::Cluster));
    assert!(json.contains("\"execution\":\"cluster\""));
}

// is_experience_quality：trim + 大小写不敏感（读取宽容 = quality 字段
// 声明的既定语义）。单一真相源——规格闸/milestone 归一/原型机器闸三
// 消费点同口径；此前的裸 `== "experience"`（原型闸）对 `"Experience"`
// 档静默落空（同族解析漂移，BUG-20261109-010 横向修复）。
#[test]
fn is_experience_quality_trim_and_case_insensitive() {
    let mk = |quality: &str| -> Issue {
        Issue {
            id: 1,
            number: "NB-1".into(),
            title: "t".into(),
            description: String::new(),
            status: IssueStatus::Todo,
            priority: priority::MEDIUM,
            assignee: None,
            assignee_id: None,
            creator: crate::assignment::Actor::admin("admin"),
            parent_issue_id: None,
            project_id: None,
            due_date: None,
            position: 0,
            acceptance_criteria: None,
            origin: None,
            required_role: None,
            required_tags: Vec::new(),
            required_profession: None,
            required_backend: None,
            required_capabilities: Vec::new(),
            requires_evidence: false,
            hidden: false,
            quality: quality.to_string(),
            unattended: None,
            milestone: false,
            execution: None,
            created_at: 0,
            updated_at: 0,
        }
    };
    assert!(mk("experience").is_experience_quality());
    assert!(mk("Experience").is_experience_quality());
    assert!(mk("EXPERIENCE").is_experience_quality());
    assert!(mk("  experience  ").is_experience_quality());
    assert!(!mk("").is_experience_quality(), "空串 = 标准档");
    assert!(!mk("standard").is_experience_quality());
    assert!(!mk("experiences").is_experience_quality());
}

// ---------------------------------------------------------------------------
// ExecutionTier（看板执行团队双档，v29）：词表 / 解析 / 生效档位单一真相源。
// ---------------------------------------------------------------------------

#[test]
fn test_execution_tier_serde_snake_case() {
    assert_eq!(
        serde_json::to_string(&ExecutionTier::Local).unwrap(),
        "\"local\""
    );
    assert_eq!(
        serde_json::to_string(&ExecutionTier::Cluster).unwrap(),
        "\"cluster\""
    );
    let de: ExecutionTier = serde_json::from_str("\"cluster\"").unwrap();
    assert_eq!(de, ExecutionTier::Cluster);
}

#[test]
fn test_execution_tier_str_roundtrip() {
    for t in [ExecutionTier::Local, ExecutionTier::Cluster] {
        assert_eq!(ExecutionTier::from_str(t.as_str()), Some(t));
        // 前后空白宽容（trim）；大小写**不折叠**（词表精确匹配，同
        // IssueStatus::from_str 口径——大写按未知值落 None）。
        assert_eq!(
            ExecutionTier::from_str(&format!(" {} ", t.as_str())),
            Some(t)
        );
        assert_eq!(
            ExecutionTier::from_str(&t.as_str().to_uppercase()),
            None,
            "大小写不折叠：大写按未知值处理"
        );
    }
    // 未知值 = None（读路径宽容落默认的依据；写路径 loud 拒绝的依据）。
    assert_eq!(ExecutionTier::from_str(""), None);
    assert_eq!(ExecutionTier::from_str("hybrid"), None);
    assert_eq!(ExecutionTier::from_str("manager_self"), None);
    assert_eq!(ExecutionTier::from_str("本地"), None);
}

#[test]
fn test_execution_tier_default_and_resolve() {
    // 默认 = 本地档（拍板：不存在第三档；Project.execution #[serde(default)] 的依据）。
    assert_eq!(ExecutionTier::default(), ExecutionTier::Local);
    assert_eq!(ExecutionTier::DEFAULT, ExecutionTier::Local);
    // 生效档位解析（单一真相源）：单据显式 > 项目档。
    assert_eq!(
        ExecutionTier::resolve(Some(ExecutionTier::Local), ExecutionTier::Cluster),
        ExecutionTier::Local
    );
    assert_eq!(
        ExecutionTier::resolve(Some(ExecutionTier::Cluster), ExecutionTier::Local),
        ExecutionTier::Cluster
    );
    // 未表态 = 跟随项目档（动态继承）。
    assert_eq!(
        ExecutionTier::resolve(None, ExecutionTier::Cluster),
        ExecutionTier::Cluster
    );
    assert_eq!(
        ExecutionTier::resolve(None, ExecutionTier::Local),
        ExecutionTier::Local
    );
}

// ---------------------------------------------------------------------------
// Wave4 覆盖批次：is_terminal / allowed_targets 全臂。
// ---------------------------------------------------------------------------

#[test]
fn is_terminal_only_done_and_cancelled() {
    assert!(IssueStatus::Done.is_terminal());
    assert!(IssueStatus::Cancelled.is_terminal());
    assert!(!IssueStatus::Backlog.is_terminal());
    assert!(!IssueStatus::Todo.is_terminal());
    assert!(!IssueStatus::InProgress.is_terminal());
    assert!(!IssueStatus::InReview.is_terminal());
    assert!(!IssueStatus::Blocked.is_terminal());
}

#[test]
fn allowed_targets_covers_every_status() {
    assert_eq!(
        IssueStatus::Backlog.allowed_targets(),
        "todo/in_progress/done/blocked/cancelled"
    );
    assert_eq!(
        IssueStatus::Todo.allowed_targets(),
        "in_progress/done/blocked/cancelled"
    );
    assert_eq!(
        IssueStatus::InProgress.allowed_targets(),
        "in_review/done/blocked/cancelled"
    );
    assert_eq!(
        IssueStatus::InReview.allowed_targets(),
        "in_progress/done/blocked/cancelled"
    );
    assert_eq!(
        IssueStatus::Blocked.allowed_targets(),
        "todo/in_progress/cancelled"
    );
    assert_eq!(IssueStatus::Done.allowed_targets(), "（终态）");
    assert_eq!(
        IssueStatus::Cancelled.allowed_targets(),
        "backlog（issue.reopen）"
    );
}

/// 编号排序键：数值序压倒字典序（BUG-20261116-042 回归锁）。
/// 字典序直排 "NB-10" < "NB-2"；键必须按解析后的整数比较。
#[test]
fn issue_number_sort_key_numeric_beats_lexicographic() {
    let mut nums = ["NB-10", "NB-2", "NB-100", "NB-9"];
    nums.sort_by_key(|n| issue_number_sort_key(n));
    assert_eq!(nums, ["NB-2", "NB-9", "NB-10", "NB-100"]);
}

/// 不可解析编号垫底、垫底层内按原串字典序（对齐 RFC3339 解析失败惯例）。
#[test]
fn issue_number_sort_key_unparseable_last_lexicographic() {
    let mut nums = ["NB-3", "custom-x", "NB-20", "custom-a"];
    nums.sort_by_key(|n| issue_number_sort_key(n));
    assert_eq!(nums, ["NB-3", "NB-20", "custom-a", "custom-x"]);
}

/// BUG-20261125-080 回归锁：parse_priority 值域矩阵——越界（含旧裸
/// `as i32` 会截断成 i32::MIN 的 2^31）与非整数 loud 报错；缺席/null
/// 透传 None；0-3 原值返回。单一真相源：WSAPI 三入口 + CLI + agent
/// 工具共用本函数。
#[test]
fn parse_priority_domain_matrix() {
    // 缺席 / null → None（缺省语义由调用方决定）。
    assert_eq!(priority::parse_priority(None).unwrap(), None);
    assert_eq!(
        priority::parse_priority(Some(&serde_json::Value::Null)).unwrap(),
        None
    );
    // 0-3 合法域原值返回。
    for (raw, want) in [
        (0i64, priority::LOW),
        (1, priority::MEDIUM),
        (2, priority::HIGH),
        (3, priority::URGENT),
    ] {
        assert_eq!(
            priority::parse_priority(Some(&serde_json::json!(raw))).unwrap(),
            Some(want),
            "priority {raw} 必须原值通过"
        );
    }
    // 越界 → loud 报错（2^31 = 旧截断形态的实锤输入）。
    for bad in [-1i64, 4, 100, 2147483648, 4294967297, -2147483649] {
        assert!(
            priority::parse_priority(Some(&serde_json::json!(bad))).is_err(),
            "priority {bad} 必须越界拒绝"
        );
    }
    // 非整数（字符串/浮点）→ loud 报错。
    assert!(priority::parse_priority(Some(&serde_json::json!("high"))).is_err());
    assert!(priority::parse_priority(Some(&serde_json::json!(1.5))).is_err());
}

// --- 恢复动作窗口锚（NB-49 死循环根修二段）----------------------------------

fn mk_comment(ctype: CommentType, content: &str, created_at: i64) -> Comment {
    Comment {
        id: 0,
        issue_id: 1,
        author: crate::assignment::Actor::system("board"),
        content: content.to_string(),
        parent_id: None,
        ctype,
        created_at,
    }
}

/// `latest_recovery_action_at` 语义钉死：只认 `ctype=System` 且内容含
/// 恢复标记的评论（用户普通评论引用原文不算）；多条取最新；无 = None。
#[test]
fn latest_recovery_action_at_semantics() {
    // 无评论 = None。
    assert_eq!(latest_recovery_action_at(&[]), None);
    // System + 三种恢复标记 → 命中。
    assert_eq!(
        latest_recovery_action_at(&[mk_comment(
            CommentType::System,
            "🔁 人工触发重新验收评审（review.retrigger）",
            100
        )]),
        Some(100)
    );
    // 打回升级臂（带后缀）→ 前缀匹配命中。
    assert_eq!(
        latest_recovery_action_at(&[mk_comment(
            CommentType::System,
            "🔁 人工打回升级停车（review.retrigger）——自动验收重新开始，返工预算已重置",
            100
        )]),
        Some(100)
    );
    // 续做完成臂 → 命中。
    assert_eq!(
        latest_recovery_action_at(&[mk_comment(
            CommentType::System,
            "🔄 停车续做（board.resume）完成：\n\n四门禁全绿",
            100
        )]),
        Some(100)
    );
    // 非 System 类型（普通评论引用原文）→ 不算（防用户 chatter 推进窗口）。
    assert_eq!(
        latest_recovery_action_at(&[mk_comment(
            CommentType::Comment,
            "🔄 停车续做（board.resume）完成：这句只是引用",
            100
        )]),
        None
    );
    // 多条恢复动作 → 取最新。
    assert_eq!(
        latest_recovery_action_at(&[
            mk_comment(
                CommentType::System,
                "🔁 人工触发重新验收评审（review.retrigger）",
                100
            ),
            mk_comment(
                CommentType::System,
                "🔄 停车续做（board.resume）完成：二次续做",
                300
            ),
        ]),
        Some(300)
    );
    // 恢复动作与普通评论混排 → 只看恢复动作。
    assert_eq!(
        latest_recovery_action_at(&[
            mk_comment(CommentType::Comment, "普通讨论", 50),
            mk_comment(
                CommentType::System,
                "🔁 人工触发重新验收评审（review.retrigger）",
                100
            ),
            mk_comment(CommentType::Comment, "后续普通讨论", 200),
        ]),
        Some(100)
    );
}
