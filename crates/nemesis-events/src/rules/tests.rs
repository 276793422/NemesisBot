use super::*;
use std::path::PathBuf;

fn fs_rule(id: &str, root: &str, glob: Option<&str>) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "fs".to_string(),
            path: PathBuf::from(root),
            glob: glob.map(String::from),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "变化 {paths} 共 {count}".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

#[test]
fn rule_matches_requires_fs_kind_and_root_prefix() {
    let r = fs_rule("a", "C:/logs/build", None);
    assert!(rule_matches(&r, &PathBuf::from("C:/logs/build/x.txt")));
    assert!(rule_matches(&r, &PathBuf::from("C:/logs/build/sub/y.txt")));
    // component 级前缀：同前缀字符串但不同组件不算命中
    assert!(!rule_matches(&r, &PathBuf::from("C:/logs/build2/x.txt")));
    assert!(!rule_matches(&r, &PathBuf::from("C:/logs/other/x.txt")));
    let mut non_fs = fs_rule("b", "C:/x", None);
    non_fs.watch.kind = "webhook".to_string();
    assert!(!rule_matches(&non_fs, &PathBuf::from("C:/x/y")));
}

#[test]
fn rule_matches_glob_on_file_name_only() {
    let r = fs_rule("a", "C:/logs", Some("*.log"));
    assert!(rule_matches(&r, &PathBuf::from("C:/logs/app.log")));
    assert!(rule_matches(&r, &PathBuf::from("C:/logs/sub/app.log")));
    assert!(!rule_matches(&r, &PathBuf::from("C:/logs/app.txt")));
    // glob 不对路径中段匹配：目录名 app.log 下的 x.txt 不命中
    assert!(!rule_matches(&r, &PathBuf::from("C:/logs/app.log/x.txt")));
}

/// BUG-20261213-037 回归锁：Windows FS 大小写不敏感语义（NTFS 默认）——
/// notify 事件叶名恒为盘上真实大小写，配置根/glob 是手输形态，逐字节
/// 比较对大小写差异恒假 = 规则装载零告警永不命中（静默死规则家族）。
/// cfg(windows) 生效；cfg(not(windows)) 反向钉住（Linux ext4 大小写敏感
/// 保持逐字节）。大小写归一不得弱化组件边界（build2 ≠ build）。
#[test]
fn rule_matches_windows_fs_case_insensitive() {
    let r = fs_rule("a", "C:/Logs/Build", Some("*.log"));
    #[cfg(windows)]
    {
        assert!(rule_matches(&r, &PathBuf::from("C:\\LOGS\\BUILD\\X.LOG")));
        assert!(rule_matches(&r, &PathBuf::from("c:\\logs\\build\\app.LOG")));
        assert!(!rule_matches(&r, &PathBuf::from("C:\\LOGS\\BUILD2\\x.log")));
    }
    #[cfg(not(windows))]
    {
        assert!(!rule_matches(&r, &PathBuf::from("C:/LOGS/BUILD/X.LOG")));
        assert!(rule_matches(&r, &PathBuf::from("C:/Logs/Build/x.log")));
    }
}

#[test]
fn validate_keeps_good_rules_and_collects_warnings() {
    let good = fs_rule("ok", "C:/logs", None);
    let out = validate(vec![
        good,
        fs_rule("", "C:/x", None),    // 空 id
        fs_rule("dup", "C:/x", None), // id 重复（首条在前）
        fs_rule("dup", "C:/y", None), // id 重复（本条剔除）
        {
            // 未知 kind（放行集 fs/webhook/proc/sys/probe 之外）→ 剔除。
            let mut r = fs_rule("kind", "C:/x", None);
            r.watch.kind = "quantum".to_string();
            r
        },
        fs_rule("nopath", "", None), // 空 path
        {
            let mut r = fs_rule("nosession", "C:/x", None);
            r.deliver.session_key = "  ".to_string();
            r
        },
        {
            let mut r = fs_rule("badsession", "C:/x", None);
            r.deliver.session_key = "bare-session-id".to_string();
            r
        },
        {
            let mut r = fs_rule("noprompt", "C:/x", None);
            r.deliver.prompt = "".to_string();
            r
        },
    ]);
    assert_eq!(out.rules.len(), 2);
    assert_eq!(out.rules[0].id, "ok");
    assert_eq!(out.rules[1].id, "dup"); // 重复 id 保留首条
    assert_eq!(out.warnings.len(), 7);
    // bare id 警告点名错路由原因
    assert!(out.warnings.iter().any(|w| w.contains("preset 形态")));
}

#[test]
fn defaults_resolution() {
    let d = DeliverSpec {
        session_key: "agent:main:session:t".to_string(),
        prompt: "p".to_string(),
        cooldown_secs: None,
        merge_window_secs: None,
        max_per_hour: None,
        enabled: None,
    };
    assert_eq!(d.cooldown_secs_or_default(), 60);
    assert_eq!(d.merge_window_secs_or_default(), 5);
    assert_eq!(d.max_per_hour_or_default(), 10);
    assert!(d.enabled_or_default());
    let zero = DeliverSpec {
        cooldown_secs: Some(0),
        merge_window_secs: Some(0),
        max_per_hour: Some(0),
        enabled: Some(false),
        ..d
    };
    assert_eq!(zero.cooldown_secs_or_default(), 0);
    assert_eq!(zero.max_per_hour_or_default(), 0);
    assert!(!zero.enabled_or_default());
}

#[test]
fn load_missing_file_is_empty_ok() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config").join("events.json");
    let out = load_rules(&path).unwrap();
    assert!(out.rules.is_empty());
    assert!(out.warnings.is_empty());
}

#[test]
fn load_roundtrip_preserves_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    let rules = vec![EventRule {
        id: "r1".to_string(),
        watch: WatchSpec {
            kind: "fs".to_string(),
            path: PathBuf::from("C:/logs"),
            glob: Some("*.log".to_string()),
            debounce_ms: Some(300),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agents:main:session:x".to_string(),
            prompt: "文件 {path} 更新".to_string(),
            cooldown_secs: Some(0),
            merge_window_secs: Some(1),
            max_per_hour: Some(0),
            enabled: Some(false),
        },
    }];
    save_rules(&path, &rules).unwrap();
    let out = load_rules(&path).unwrap();
    assert_eq!(out.rules.len(), 1);
    assert_eq!(out.rules[0].id, "r1");
    assert_eq!(out.rules[0].watch.glob.as_deref(), Some("*.log"));
    assert_eq!(out.rules[0].watch.debounce_ms, Some(300));
    assert_eq!(out.rules[0].deliver.cooldown_secs, Some(0));
    assert_eq!(out.rules[0].deliver.merge_window_secs, Some(1));
    assert_eq!(out.rules[0].deliver.max_per_hour, Some(0));
    assert_eq!(out.rules[0].deliver.enabled, Some(false));
}

#[test]
fn bom_prefixed_rules_file_loads() {
    // BUG-20261221-028 回归锁：记事本「带 BOM 的 UTF-8」保存的 events.json
    // 必须正常加载（裸 read_to_string 时代 → parse Err → 启动旧集为空 =
    // 规则静默永不加载）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    let rules = vec![EventRule {
        id: "bom-r1".to_string(),
        watch: WatchSpec {
            kind: "fs".to_string(),
            path: PathBuf::from("C:/logs"),
            glob: Some("*.log".to_string()),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agents:main:session:x".to_string(),
            prompt: "文件 {path} 更新".to_string(),
            cooldown_secs: Some(0),
            merge_window_secs: Some(1),
            max_per_hour: Some(0),
            enabled: Some(false),
        },
    }];
    save_rules(&path, &rules).unwrap();
    let body = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("\u{feff}{}", body)).unwrap();
    let out = load_rules(&path).unwrap();
    assert_eq!(out.rules.len(), 1, "BOM 前缀文件必须解析出规则");
    assert_eq!(out.rules[0].id, "bom-r1");
}

#[test]
fn load_parse_error_is_err() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    std::fs::write(&path, "[{broken").unwrap();
    assert!(load_rules(&path).is_err());
}

// ── 事件源扩展：按 kind 校验（webhook / proc / sys）───────────────────

fn rule_with_watch(id: &str, watch: WatchSpec) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch,
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "{payload}".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

fn webhook_rule(token: Option<&str>) -> EventRule {
    // id 由参数派生（同批多条规则 id 必须唯一——id 去重校验先行，
    // 撞 id 会把 kind 校验的断言吃掉）。
    rule_with_watch(
        &format!("wh-{token:?}"),
        WatchSpec {
            kind: "webhook".to_string(),
            token: token.map(String::from),
            ..Default::default()
        },
    )
}

fn proc_rule(job_id: Option<u64>, pattern: Option<&str>) -> EventRule {
    rule_with_watch(
        &format!("pr-{job_id:?}-{pattern:?}"),
        WatchSpec {
            kind: "proc".to_string(),
            job_id,
            pattern: pattern.map(String::from),
            ..Default::default()
        },
    )
}

fn sys_rule(metric: Option<&str>, above: Option<f64>, below: Option<f64>) -> EventRule {
    rule_with_watch(
        &format!("sy-{metric:?}-{above:?}-{below:?}"),
        WatchSpec {
            kind: "sys".to_string(),
            metric: metric.map(String::from),
            above,
            below,
            ..Default::default()
        },
    )
}

#[test]
fn webhook_rules_require_token() {
    let out = validate(vec![webhook_rule(Some("s3cret")), webhook_rule(None)]);
    assert_eq!(out.rules.len(), 1);
    assert_eq!(out.rules[0].watch.token.as_deref(), Some("s3cret"));
    assert!(out.warnings.iter().any(|w| w.contains("token")));
}

#[test]
fn proc_rules_require_job_id_and_compilable_pattern() {
    let out = validate(vec![
        proc_rule(Some(7), Some("(?i)error|FAILED")),
        proc_rule(None, Some("err")),          // 缺 job_id
        proc_rule(Some(7), None),              // 缺 pattern
        proc_rule(Some(7), Some("(unclosed")), // 非法正则
    ]);
    assert_eq!(out.rules.len(), 1);
    assert_eq!(out.rules[0].watch.job_id, Some(7));
    assert!(out.warnings.iter().any(|w| w.contains("job_id")));
    assert!(out.warnings.iter().any(|w| w.contains("pattern")));
    assert!(out.warnings.iter().any(|w| w.contains("非法正则")));
}

#[test]
fn sys_rules_require_metric_and_above_with_below_below_above() {
    let out = validate(vec![
        sys_rule(Some("cpu"), Some(90.0), Some(80.0)),
        sys_rule(Some("mem"), Some(95.0), None), // below 缺省 = above-10
        sys_rule(None, Some(90.0), None),        // 缺 metric
        sys_rule(Some("gpu"), Some(90.0), None), // 未知 metric
        sys_rule(Some("cpu"), None, None),       // 缺 above
        sys_rule(Some("cpu"), Some(105.0), None), // above 越界
        sys_rule(Some("disk"), Some(50.0), Some(60.0)), // below ≥ above 滞回永不回落
    ]);
    assert_eq!(out.rules.len(), 2);
    assert_eq!(out.rules[0].watch.sys_below_or_default(), Some(80.0));
    assert_eq!(out.rules[1].watch.sys_below_or_default(), Some(85.0));
    assert!(out.warnings.iter().any(|w| w.contains("cpu|mem|disk")));
    assert!(out.warnings.iter().any(|w| w.contains("below")));
}

#[test]
fn sys_below_non_positive_and_zero_above_rejected_default_stays_recoverable() {
    // BUG-20261121-033：使用率口径值域 [0,100]——below ≤ 0（显式 0/负值）
    // 与 above=0（恒触发）都让「value < below」不可达，滞回永不回 normal，
    // 规则首次触发后永久卡 firing、事实死亡。校验按自身声明的不变量收口：
    // below 须在 (0, above) 开区间、above 须 > 0；缺省解析保证可回落
    // （above ≤ 10 取 above 一半而非钳 0）。
    let out = validate(vec![
        sys_rule(Some("cpu"), Some(90.0), Some(0.0)), // below=0：永不回落
        sys_rule(Some("mem"), Some(90.0), Some(-5.0)), // below 负值：永不回落
        sys_rule(Some("cpu"), Some(0.0), None),       // above=0：恒触发且不可回落
        sys_rule(Some("cpu"), Some(8.0), None),       // 低阈值合法：缺省 below = 4 可回落
    ]);
    assert_eq!(out.rules.len(), 1);
    assert_eq!(out.rules[0].watch.above, Some(8.0));
    assert_eq!(
        out.rules[0].watch.sys_below_or_default(),
        Some(4.0),
        "above ≤ 10 的缺省 below 取一半（可回落），不再钳 0"
    );
    assert_eq!(out.warnings.len(), 3);
    assert!(
        out.warnings
            .iter()
            .all(|w| w.contains("below") || w.contains(">0")),
        "警告须点名 below 区间 / above>0 缺口: {:?}",
        out.warnings
    );
}

// ── 事件源扩展 P2：probe 探测源 + cron 砍单 ──────────────────────────

fn probe_rule(
    probe_type: Option<&str>,
    target: Option<&str>,
    interval_secs: Option<u64>,
    timeout_secs: Option<u64>,
) -> EventRule {
    rule_with_watch(
        &format!("pb-{probe_type:?}-{target:?}-{interval_secs:?}-{timeout_secs:?}"),
        WatchSpec {
            kind: "probe".to_string(),
            probe_type: probe_type.map(String::from),
            target: target.map(String::from),
            interval_secs,
            timeout_secs,
            ..Default::default()
        },
    )
}

#[test]
fn probe_rules_require_type_target_interval_and_timeout() {
    let out = validate(vec![
        probe_rule(
            Some("http"),
            Some("https://a.example.com/health"),
            None,
            None,
        ),
        probe_rule(Some("tcp"), Some("127.0.0.1:8080"), Some(5), Some(3)),
        probe_rule(Some("command"), Some("cmd /c exit 0"), None, None),
        // 缺 probe_type
        probe_rule(None, Some("https://a.example.com"), None, None),
        // 未知 probe_type
        probe_rule(Some("icmp"), Some("a.example.com"), None, None),
        // http 目标非 URL
        probe_rule(Some("http"), Some("a.example.com/health"), None, None),
        // tcp 目标缺端口 / 端口非法
        probe_rule(Some("tcp"), Some("127.0.0.1"), None, None),
        probe_rule(Some("tcp"), Some("127.0.0.1:0"), None, None),
        probe_rule(Some("tcp"), Some("127.0.0.1:99999"), None, None),
        // command 目标为空 / 纯空白
        probe_rule(Some("command"), Some("   "), None, None),
        // interval 低于下限（防把外部端点打成压力测试）
        probe_rule(Some("http"), Some("https://a.example.com"), Some(4), None),
        // timeout=0（永不超时）
        probe_rule(Some("http"), Some("https://a.example.com"), None, Some(0)),
        // timeout 超上界（BUG-20261205-015：超大值同为「永不超时」——探测
        // 任务被静默端点永久吊死且按周期无界堆积）
        probe_rule(
            Some("http"),
            Some("https://a.example.com"),
            None,
            Some(3601),
        ),
    ]);
    assert_eq!(
        out.rules.len(),
        3,
        "合法三条：http 缺省周期 / tcp 全字段 / command"
    );
    assert_eq!(
        out.rules[0].watch.probe_interval_or_default(),
        60,
        "interval 缺省 60"
    );
    assert_eq!(out.rules[0].watch.probe_timeout_or_default(), 10);
    assert_eq!(out.rules[1].watch.probe_interval_or_default(), 5);
    assert!(out.warnings.iter().any(|w| w.contains("probe_type")));
    assert!(out.warnings.iter().any(|w| w.contains("host:port")));
    assert!(out.warnings.iter().any(|w| w.contains("interval_secs")));
    assert!(
        out.warnings.iter().any(|w| w.contains("timeout_secs")),
        "timeout=0 与 timeout=3601 都要被剔除"
    );
    assert_eq!(
        out.warnings.len(),
        10,
        "7 条字段非法 + interval 下界 + timeout 两界"
    );
}

#[test]
fn probe_interval_upper_bound_rejects_overflow_domain() {
    // BUG-20261117-053：manager 消费面做 `interval_secs * 1000` 毫秒换算，
    // 超过 u64::MAX/1000 的输入在 release 回绕（可构造毫秒级 busy 探测）、
    // debug panic——加载闸上界拒绝，与下界 ≥5 同族算术护栏。
    let boundary = u64::MAX / 1000;
    let out = validate(vec![
        // 恰在上界：毫秒可表示，必须放行。
        probe_rule(
            Some("http"),
            Some("https://a.example.com"),
            Some(boundary),
            None,
        ),
        // 上界 +1：乘法必溢出，必须剔除。
        probe_rule(
            Some("http"),
            Some("https://b.example.com"),
            Some(boundary + 1),
            None,
        ),
        // u64::MAX：极端无意义值，必须剔除。
        probe_rule(
            Some("http"),
            Some("https://c.example.com"),
            Some(u64::MAX),
            None,
        ),
    ]);
    assert_eq!(out.rules.len(), 1, "只有恰在边界的规则放行");
    assert_eq!(out.rules[0].watch.probe_interval_or_default(), boundary);
    assert_eq!(
        out.warnings.len(),
        2,
        "越上界两条必须各带剔除警告: {:?}",
        out.warnings
    );
    assert!(out.warnings.iter().all(|w| w.contains("interval_secs")));
}

#[test]
fn cron_kind_is_cut_with_honest_reason() {
    let mut cron = sys_rule(Some("cpu"), Some(1.0), None);
    cron.watch.kind = "cron".to_string();
    cron.id = "cron-x".to_string();
    let out = validate(vec![cron]);
    assert!(out.rules.is_empty());
    assert!(
        out.warnings.iter().any(|w| w.contains("nemesis-cron")),
        "砍单理由必须点名现成通路，got: {:?}",
        out.warnings
    );
}

// ── 事件源扩展 P3：fs content_pattern ────────────────────────────────

#[test]
fn fs_blank_glob_is_rejected_as_silent_death_rule() {
    // BUG-20261130-076：`Some("")`/纯空白 glob 对任何非空 file_name 恒
    // 不匹配（wildcard_match 空模式只匹配空文本）——此前装载成功零告警
    // 永不命中 = 静默死规则。加载期 loud 剔除。
    for blank in ["", "   ", "\t"] {
        let out = validate(vec![fs_rule("blank", "C:/logs", Some(blank))]);
        assert!(out.rules.is_empty(), "空白 glob {:?} 必须剔除", blank);
        assert!(
            out.warnings.iter().any(|w| w.contains("watch.glob")),
            "warning 须点名 glob 字段，got: {:?}",
            out.warnings
        );
    }
    // None（无 glob = 全收）与内嵌空白（文件名可含空格）照常放行。
    let none_glob = validate(vec![fs_rule("none", "C:/logs", None)]);
    assert_eq!(none_glob.rules.len(), 1);
    let spaced = validate(vec![fs_rule("spaced", "C:/logs", Some("my file*.log"))]);
    assert_eq!(spaced.rules.len(), 1);
}

/// BUG-20261215-019 回归锁：含路径分隔符的 glob = 保证死规则——glob 只对
/// file_name 匹配，文件名按平台路径语义永不包含 `/`（全平台；`\` 仅
/// Windows，见下方 cfg 分界测试）。模式里的字面分隔符对任何 file_name
/// 都无法对齐（`*` 只能覆盖文本里实际存在的子串）→ wildcard_match 恒
/// false——此前装载成功零告警永不命中 = 静默死规则（BUG-20261130-076
/// 空白 glob 同族，加载期 loud 剔除）。
#[test]
fn fs_separator_glob_is_rejected_as_silent_death_rule() {
    for sep_glob in ["logs/*.log", "a/b", "*.log/x"] {
        let out = validate(vec![fs_rule("sep", "C:/logs", Some(sep_glob))]);
        assert!(out.rules.is_empty(), "分隔符 glob {:?} 必须剔除", sep_glob);
        assert!(
            out.warnings.iter().any(|w| w.contains("路径分隔符")),
            "warning 须点名分隔符死因，got: {:?}",
            out.warnings
        );
    }
    // 通配符不救：`*` 覆盖不了文本里不存在的分隔符。
    let out = validate(vec![fs_rule("star", "C:/logs", Some("*/build/*.log"))]);
    assert!(out.rules.is_empty(), "含分隔符的通配形态同样必死，须剔除");
    // 无分隔符 glob 照常放行（含 `?`）。
    let ok = validate(vec![fs_rule("ok", "C:/logs", Some("a?b*.log"))]);
    assert_eq!(ok.rules.len(), 1);
}

#[cfg(windows)]
#[test]
fn fs_backslash_glob_rejected_on_windows() {
    // `\` 在 Windows 是路径分隔符——file_name 永不包含，模式必死。
    let out = validate(vec![fs_rule("bs", "C:/logs", Some("sub\\x.log"))]);
    assert!(out.rules.is_empty());
    assert!(out.warnings.iter().any(|w| w.contains("路径分隔符")));
}

#[cfg(not(windows))]
#[test]
fn fs_backslash_glob_is_literal_on_linux() {
    // Linux 反斜杠是合法文件名字符——`\` glob 可能真实命中（字面匹配
    // 文件 `sub\x.log`），放行不拦（平台语义分界，037 同款）。
    let out = validate(vec![fs_rule("bs", "/logs", Some("sub\\x.log"))]);
    assert_eq!(out.rules.len(), 1);
}

#[test]
fn fs_content_pattern_compiled_at_load_and_non_fs_rejected() {
    // 合法正则放行
    let mut good = fs_rule("good", "C:/logs", None);
    good.watch.content_pattern = Some("(?i)fatal|panic".to_string());
    // 非法正则剔除
    let mut bad = fs_rule("bad", "C:/logs", None);
    bad.watch.content_pattern = Some("(unclosed".to_string());
    // content_pattern 挂非 fs kind = 死字段，loud 剔除
    let mut misplaced = webhook_rule(Some("tk"));
    misplaced.id = "misplaced".to_string();
    misplaced.watch.content_pattern = Some("x".to_string());
    let out = validate(vec![good, bad, misplaced]);
    assert_eq!(out.rules.len(), 1);
    assert_eq!(out.rules[0].id, "good");
    assert!(
        out.warnings
            .iter()
            .any(|w| w.contains("content_pattern 非法正则"))
    );
    assert!(out.warnings.iter().any(|w| w.contains("fs 专属字段")));
}

#[test]
fn roundtrip_preserves_multi_kind_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    let rules = vec![
        webhook_rule(Some("tk")),
        proc_rule(Some(3), Some("ERR")),
        sys_rule(Some("disk"), Some(90.0), Some(75.0)),
    ];
    save_rules(&path, &rules).unwrap();
    let out = load_rules(&path).unwrap();
    assert_eq!(out.rules.len(), 3);
    assert_eq!(out.rules[0].watch.token.as_deref(), Some("tk"));
    assert_eq!(out.rules[1].watch.job_id, Some(3));
    assert_eq!(out.rules[1].watch.pattern.as_deref(), Some("ERR"));
    assert_eq!(out.rules[2].watch.metric.as_deref(), Some("disk"));
    assert_eq!(out.rules[2].watch.above, Some(90.0));
    assert_eq!(out.rules[2].watch.below, Some(75.0));
}

#[test]
fn roundtrip_preserves_probe_and_content_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    let mut content = fs_rule("log-filter", "C:/logs", Some("*.log"));
    content.watch.content_pattern = Some("(?i)fatal|panic".to_string());
    let rules = vec![
        probe_rule(
            Some("http"),
            Some("https://api.example.com/health"),
            Some(120),
            Some(15),
        ),
        content,
    ];
    save_rules(&path, &rules).unwrap();
    let out = load_rules(&path).unwrap();
    assert_eq!(out.rules.len(), 2);
    let p = &out.rules[0].watch;
    assert_eq!(p.probe_type.as_deref(), Some("http"));
    assert_eq!(p.target.as_deref(), Some("https://api.example.com/health"));
    assert_eq!(p.interval_secs, Some(120));
    assert_eq!(p.timeout_secs, Some(15));
    let c = &out.rules[1].watch;
    assert_eq!(
        c.content_pattern.as_deref(),
        Some("(?i)fatal|panic"),
        "content_pattern 必须往返保真（typed save 不抹字段）"
    );
}

#[test]
fn whitespace_padded_lethal_arms_rejected_lenient_arms_pinned() {
    // BUG-20261212-039：校验面用 trim 值、消费面用原值的致死臂 loud 剔除
    // （webhook token 原值常量时间比对必 401；tcp target 原值连接恒 down
    // 永无翻转——glob 空白同族「装载零告警永不命中 = 静默死规则」纪律）。
    // 宽容面钉住：http（URL 解析器自 trim）/ command（空白切分自忽略）
    // 两臂空白无害，刻意放行——既有可用配置零回归。
    let out = validate(vec![
        webhook_rule(Some(" s3cret ")),
        webhook_rule(Some("s3cret")),
        probe_rule(Some("tcp"), Some(" 127.0.0.1:8080 "), Some(5), None),
        probe_rule(Some("tcp"), Some("127.0.0.1:8080"), Some(5), None),
        probe_rule(
            Some("http"),
            Some(" https://a.example.com/health "),
            None,
            None,
        ),
        probe_rule(Some("command"), Some(" cmd /c exit 0 "), None, None),
    ]);
    assert_eq!(out.rules.len(), 4, "两致死臂剔除、四条保留");
    assert_eq!(
        out.warnings
            .iter()
            .filter(|w| w.contains("首尾空白"))
            .count(),
        2,
        "token 与 tcp target 各一条空白告警"
    );
    assert!(
        out.rules
            .iter()
            .any(|r| r.watch.token.as_deref() == Some("s3cret")),
        "干净 token 保留"
    );
    assert!(
        out.rules
            .iter()
            .any(|r| r.watch.target.as_deref() == Some("127.0.0.1:8080")),
        "干净 tcp target 保留"
    );
    assert!(
        out.rules
            .iter()
            .any(|r| r.watch.target.as_deref() == Some(" https://a.example.com/health ")),
        "http 空白包裹保留（宽容面）"
    );
    assert!(
        out.rules
            .iter()
            .any(|r| r.watch.target.as_deref() == Some(" cmd /c exit 0 ")),
        "command 空白包裹保留（宽容面）"
    );
}
