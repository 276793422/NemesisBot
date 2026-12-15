//! profile 单元测试——schema v1 解析 / 注册表解析链 / 排除前缀 / 轮次锚点。

use super::*;
use std::fs;

fn temp_dir(tag: &str) -> crate::testutil::TempDir {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    // uniq 用进程内序号（并行线程同毫秒也不撞）；pid 已由守卫拼进路径。
    crate::testutil::TempDir::new(
        &format!("profile-{tag}"),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) as u128,
    )
}

const PROFILE_A: &str = r#"{
  "profile_version": 1,
  "profile_id": "sample-ctf",
  "title": "样例赛制",
  "environment": {
    "目标形态": "Linux Web 应用",
    "平台约定": "AWD 攻防",
    "扫描根默认": "C:/samples/www",
    "排除目录": ["node_modules", ".git/", "vendor\\cache"]
  },
  "scoring": {
    "identify": {"形态正则": ["flag\\{[^}]+\\}"]},
    "round": {"时间结构": "固定间隔轮换", "轮次时长": "30min", "开赛时刻": "2026-12-06T09:00:00+08:00"}
  },
  "actions": {"允许动作边界": "禁 DoS 类"},
  "terminology": {"得分物": "flag", "轮次": "回合"}
}"#;

const PROFILE_B: &str = r#"{
  "profile_version": 1,
  "profile_id": "sample-ctf-b",
  "title": "另一赛制",
  "environment": {"扫描根默认": "/var/www"},
  "terminology": {"得分物": "凭证"}
}"#;

/// 完整档案解析：按键消费四处 + 透传三段。
#[test]
fn parse_full_profile() {
    let p = parse_profile(PROFILE_A, "a.json").unwrap();
    assert_eq!(p.profile_id, "sample-ctf");
    assert_eq!(p.title.as_deref(), Some("样例赛制"));
    assert_eq!(p.scan_root_default.as_deref(), Some("C:/samples/www"));
    assert_eq!(
        p.exclude_prefixes,
        vec!["node_modules/", ".git/", "vendor/cache/"],
        "排除前缀归一（补尾斜杠 + 反斜杠转正）"
    );
    let r = p.round.expect("round 两键齐备应解析");
    assert_eq!(r.duration_secs, 1800);
    let anchor = parse_rfc3339_ms("2026-12-06T09:00:00+08:00").unwrap();
    assert_eq!(r.start_ms, anchor);
    assert_eq!(
        p.terminology.get("得分物").map(String::as_str),
        Some("flag")
    );
    assert!(p.scoring.get("identify").is_some(), "scoring 透传");
    assert!(p.actions.get("允许动作边界").is_some(), "actions 透传");
}

/// 极简档案（只有必填键）合法；scoring 缺席 → round None。
#[test]
fn parse_minimal_profile() {
    let p = parse_profile(PROFILE_B, "b.json").unwrap();
    assert!(p.round.is_none());
    assert!(p.scan_root_default.is_some());
    assert!(p.exclude_prefixes.is_empty());
}

/// 坏档案诚实拒：版本不认识 / id 词表越界 / round 半配 / 类型错。
#[test]
fn parse_rejects_corruption() {
    for (raw, expect) in [
        (
            r#"{"profile_version": 2, "profile_id": "x"}"#,
            "profile_version",
        ),
        (
            r#"{"profile_version": 1, "profile_id": "坏ID"}"#,
            "profile_id 非法",
        ),
        (
            r#"{"profile_version": 1, "profile_id": "x", "scoring": {"round": {"开赛时刻": "2026-01-01T00:00:00Z"}}}"#,
            "轮次时长",
        ),
        (
            r#"{"profile_version": 1, "profile_id": "x", "scoring": {"round": {"轮次时长": "1h"}}}"#,
            "开赛时刻",
        ),
        (
            r#"{"profile_version": 1, "profile_id": "x", "terminology": {"a": 1}}"#,
            "terminology",
        ),
        (
            r#"{"profile_version": 1, "profile_id": "x", "environment": []}"#,
            "environment",
        ),
        (
            r#"{"profile_version": 1, "profile_id": "x", "environment": {"排除目录": "a"}}"#,
            "排除目录",
        ),
    ] {
        let e = parse_profile(raw, "bad.json").unwrap_err();
        assert!(e.contains(expect), "拒因[{expect}]未出现: {e}");
    }
}

/// round 半配的拒因点名缺的那一键（上面表格里的两例专门验证报错文本）。
#[test]
fn round_partial_reports_missing_key() {
    let e = parse_profile(
        r#"{"profile_version": 1, "profile_id": "x", "scoring": {"round": {"开赛时刻": "2026-01-01T00:00:00Z"}}}"#,
        "bad.json",
    )
    .unwrap_err();
    assert!(e.contains("轮次时长"), "{e}");
    assert!(!e.contains("开赛时刻"), "拒因不应误报已给键: {e}");
}

/// 排除前缀匹配语义（尾斜杠前缀）。
#[test]
fn exclusion_matching() {
    let prefixes = vec!["node_modules/".to_string(), ".git/".to_string()];
    assert!(is_excluded("node_modules/pkg/x.js", &prefixes));
    assert!(is_excluded(".git/config", &prefixes));
    assert!(
        !is_excluded("app/node.js", &prefixes),
        "前缀整段匹配不含子串"
    );
    assert!(!is_excluded("src/x.php", &prefixes));
    assert_eq!(
        normalize_exclude_prefix(""),
        "/",
        "空串归一为不可能匹配的 /（等价失效，保守不排除一切）"
    );
}

/// 轮次锚点：轮次计算与未开赛态。
#[test]
fn round_anchor_math() {
    let start = parse_rfc3339_ms("2026-12-06T09:00:00Z").unwrap();
    let r = RoundAnchor {
        start_ms: start,
        duration_secs: 600, // 10min
        raw_start: String::new(),
        raw_duration: "10min".to_string(),
    };
    assert_eq!(r.current_round(start), Some(1), "开赛即第 1 轮");
    assert_eq!(r.current_round(start + 599_999), Some(1));
    assert_eq!(r.current_round(start + 600_000), Some(2));
    assert_eq!(r.current_round(start - 1), None, "未开赛");
    assert_eq!(r.next_boundary_ms(start + 1000), Some(start + 600_000));
}

/// 注册表解析链：显式 id > 默认指针 > 唯一档案；多档案无指针诚实拒。
#[test]
fn registry_resolve_chain() {
    let dir = temp_dir("resolve");
    let pdir = dir.join("profiles");
    fs::create_dir_all(&pdir).unwrap();
    fs::write(pdir.join("sample-ctf.json"), PROFILE_A).unwrap();
    fs::write(pdir.join("sample-ctf-b.json"), PROFILE_B).unwrap();
    let reg = ProfileRegistry::new(&dir);

    // 多档案 + 无指针 + 无显式 id = 拒。
    let e = reg.resolve(None).unwrap_err();
    assert!(e.contains("default_profile_id"), "{e}");

    // 默认指针。
    fs::write(
        pdir.join("registry.json"),
        r#"{"default_profile_id": "sample-ctf-b"}"#,
    )
    .unwrap();
    let p = reg.resolve(None).unwrap();
    assert_eq!(p.profile_id, "sample-ctf-b");

    // 显式 id 优先于指针。
    let p = reg.resolve(Some("sample-ctf")).unwrap();
    assert_eq!(p.profile_id, "sample-ctf");
    assert_eq!(p.scan_root_default.as_deref(), Some("C:/samples/www"));

    // 显式 id 不存在 = 诚实拒。
    assert!(reg.resolve(Some("nope")).is_err());

    // 列举两份（文件名字典序："sample-ctf-b.json" < "sample-ctf.json"，
    // '-'(0x2D) < '.'(0x2E)）。
    let all = reg.list().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].profile_id, "sample-ctf-b");
    assert_eq!(all[1].profile_id, "sample-ctf");
}

/// 唯一档案无指针 = 直接可用（本机模式零配置摩擦）。
#[test]
fn registry_single_profile_no_pointer() {
    let dir = temp_dir("single");
    let pdir = dir.join("profiles");
    fs::create_dir_all(&pdir).unwrap();
    fs::write(pdir.join("sample-ctf.json"), PROFILE_A).unwrap();
    let p = ProfileRegistry::new(&dir).resolve(None).unwrap();
    assert_eq!(p.profile_id, "sample-ctf");
}

/// 空目录诚实拒。
#[test]
fn registry_empty_honest() {
    let dir = temp_dir("empty");
    fs::create_dir_all(dir.join("profiles")).unwrap();
    let e = ProfileRegistry::new(&dir).resolve(None).unwrap_err();
    assert!(e.contains("无可用赛制档案"), "{e}");
}

/// 单份档案破损 = 列举失败（fail-loud 不静默跳过）。
#[test]
fn registry_corrupt_file_fails_loud() {
    let dir = temp_dir("corrupt");
    let pdir = dir.join("profiles");
    fs::create_dir_all(&pdir).unwrap();
    fs::write(pdir.join("good.json"), PROFILE_A).unwrap();
    fs::write(pdir.join("bad.json"), "{not json").unwrap();
    assert!(ProfileRegistry::new(&dir).list().is_err());
}

/// 档案段机械渲染：术语表进入文本；两份档案产出不同文本（验收 §七.4 维一）。
#[test]
fn profile_segment_differs_by_terminology() {
    let a = parse_profile(PROFILE_A, "a.json").unwrap();
    let b = parse_profile(PROFILE_B, "b.json").unwrap();
    let sa = profile_segment(&a);
    let sb = profile_segment(&b);
    assert!(sa.contains("得分物=flag"), "{sa}");
    assert!(sb.contains("得分物=凭证"), "{sb}");
    assert_ne!(sa, sb);
}

/// 维护窗口：缺席 = None（PROFILE_A 无 maintenance 段——旧档案零迁移）。
#[test]
fn maintenance_absent_is_none() {
    let p = parse_profile(PROFILE_A, "a.json").unwrap();
    assert!(p.round.is_some());
    assert!(p.maintenance.is_none(), "无 maintenance 段 = 无窗口");
}

/// 维护窗口解析：数字秒与时长串两形态；避让推算（落窗推迟到窗口尾、
/// 窗外原样）。
#[test]
fn maintenance_parse_and_deferral() {
    let raw = r#"{
      "profile_version": 1,
      "profile_id": "maint-ctf",
      "scoring": {
        "round": {
          "开赛时刻": "2026-12-06T09:00:00+08:00",
          "轮次时长": "1h",
          "maintenance": {"轮内偏移": 300, "窗口时长": "10m"}
        }
      }
    }"#;
    let p = parse_profile(raw, "m.json").unwrap();
    let w = p.maintenance.expect("窗口在场");
    assert_eq!(w.offset_secs, 300);
    assert_eq!(w.duration_secs, 600);
    let anchor = p.round.as_ref().unwrap();
    // 发车偏移落窗内 → 推迟到窗口尾；窗外偏移原样。
    assert_eq!(
        anchor.fire_offset_secs(600, Some(&w)),
        900,
        "600 ∈ [300,900) → 推到 900"
    );
    assert_eq!(
        anchor.fire_offset_secs(300, Some(&w)),
        900,
        "窗口起点落窗 → 推到窗口尾"
    );
    assert_eq!(anchor.fire_offset_secs(0, Some(&w)), 0, "窗外偏移原样");
    assert_eq!(
        anchor.fire_offset_secs(1200, Some(&w)),
        1200,
        "窗外偏移原样"
    );
    assert_eq!(anchor.fire_offset_secs(600, None), 600, "无窗口 = 原样");
}

/// maintenance 半配（只有一键）= 档案破损诚实拒；窗口时长 0 拒。
#[test]
fn maintenance_rejects_half_config_and_zero() {
    let half = r#"{
      "profile_version": 1,
      "profile_id": "half-maint",
      "scoring": {"round": {
        "开赛时刻": "2026-12-06T09:00:00+08:00", "轮次时长": "1h",
        "maintenance": {"轮内偏移": 300}
      }}
    }"#;
    let e = parse_profile(half, "h.json").unwrap_err();
    assert!(e.contains("窗口时长"), "{e}");
    let zero = r#"{
      "profile_version": 1,
      "profile_id": "zero-maint",
      "scoring": {"round": {
        "开赛时刻": "2026-12-06T09:00:00+08:00", "轮次时长": "1h",
        "maintenance": {"轮内偏移": 300, "窗口时长": 0}
      }}
    }"#;
    let e = parse_profile(zero, "z.json").unwrap_err();
    assert!(e.contains("窗口时长必须为正"), "{e}");
    let badunit = r#"{
      "profile_version": 1,
      "profile_id": "bad-maint",
      "scoring": {"round": {
        "开赛时刻": "2026-12-06T09:00:00+08:00", "轮次时长": "1h",
        "maintenance": {"轮内偏移": "5x", "窗口时长": 600}
      }}
    }"#;
    let e = parse_profile(badunit, "b.json").unwrap_err();
    assert!(e.contains("轮内偏移"), "{e}");
}

/// BUG-20261214-015 回归锁：scan_start 的 profile_id（caller id）过 check_id
/// 单点闸——穿越/盘符形态在 store 层 id_path 死掉，目录外文件不被触达。
#[test]
fn resolve_traversal_profile_id_rejected() {
    let dir = temp_dir("t015resolve");
    let pdir = dir.join("profiles");
    fs::create_dir_all(&pdir).unwrap();
    let victim = dir.join("victim.json");
    fs::write(&victim, "{}").unwrap();

    let reg = ProfileRegistry::new(&dir);
    let e = reg.resolve(Some("../../victim")).unwrap_err();
    assert!(e.contains("非法字符"), "{e}");
    assert!(victim.exists(), "目录外文件不被触达");

    let e2 = reg.resolve(Some("C:victim")).unwrap_err();
    assert!(e2.contains("非法字符"), "{e2}");
    assert!(victim.exists(), "盘符形态不被触达");
}

/// BUG-20261216-005：数值段溢出诚实拒——轮次时长 ms 换算溢出（消费侧
/// duration_secs*1000 环绕成 0 = current_round 整除零 panic）/ 维护窗口
/// 偏移 ms 换算溢出（引擎 fire_at = 轮首 + offset*1000 环绕错算）/
/// 偏移+窗长和算溢出（fire_offset_secs 的 w_end 环绕）。解析面诚实拒，
/// 不带病上线。
#[test]
fn parse_rejects_overflowing_numeric_fields() {
    // 轮次时长：u64 域内但 *1000 溢出（s 形态不进时长解析的乘算）。
    let bad_round = PROFILE_A.replace("30min", "18446744073709551615s");
    let err = parse_profile(&bad_round, "a.json").unwrap_err();
    assert!(err.contains("溢出"), "轮次时长 ms 换算溢出拒绝: {err}");

    // 维护窗口偏移：*1000 溢出。
    let mut obj: serde_json::Value = serde_json::from_str(PROFILE_A).unwrap();
    obj["scoring"]["round"]["maintenance"] = serde_json::json!({
        "轮内偏移": 18446744073709551615u64,
        "窗口时长": 300
    });
    let raw = serde_json::to_string(&obj).unwrap();
    let err = parse_profile(&raw, "a.json").unwrap_err();
    assert!(err.contains("溢出"), "维护窗口偏移 ms 换算溢出拒绝: {err}");

    // 偏移+窗长和算溢出（偏移过得了 ms 闸、窗长巨大）。
    let mut obj: serde_json::Value = serde_json::from_str(PROFILE_A).unwrap();
    obj["scoring"]["round"]["maintenance"] = serde_json::json!({
        "轮内偏移": 1000000,
        "窗口时长": 18446744073709551615u64
    });
    let raw = serde_json::to_string(&obj).unwrap();
    let err = parse_profile(&raw, "a.json").unwrap_err();
    assert!(err.contains("溢出"), "偏移+窗长和算溢出拒绝: {err}");
}
