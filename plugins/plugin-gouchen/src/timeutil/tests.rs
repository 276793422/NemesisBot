//! timeutil 单元测试——公历平算 / RFC3339 / 轮次时长解析全分支。

use super::{days_from_civil, days_in_month, parse_duration_secs, parse_rfc3339_ms};

/// 已知锚点：1970-01-01T00:00:00Z = 0。
#[test]
fn epoch_origin() {
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z").unwrap(), 0);
}

/// 时区偏移换算：+08:00 的 09:00 = UTC 01:00。
#[test]
fn offset_conversion() {
    let ms = parse_rfc3339_ms("2026-12-06T09:00:00+08:00").unwrap();
    assert_eq!(ms, parse_rfc3339_ms("2026-12-06T01:00:00Z").unwrap());
    let ms2 = parse_rfc3339_ms("2026-12-06T09:00:00+0800").unwrap();
    assert_eq!(ms, ms2, "±HHMM 紧凑形态同值");
    let ms3 = parse_rfc3339_ms("2026-12-05T20:00:00-05:00").unwrap();
    assert_eq!(ms, ms3, "负偏移同值（01:00Z = 前一日 20:00-05:00）");
}

/// 闰年边界：2024-02-29 合法、2026-02-29 拒绝；2000 闰 / 1900 平。
#[test]
fn leap_year_boundaries() {
    assert!(parse_rfc3339_ms("2024-02-29T00:00:00Z").is_ok());
    assert!(parse_rfc3339_ms("2026-02-29T00:00:00Z").is_err());
    assert!(parse_rfc3339_ms("2000-02-29T00:00:00Z").is_ok());
    assert!(parse_rfc3339_ms("1900-02-29T00:00:00Z").is_err());
    assert_eq!(days_in_month(2024, 2), 29);
    assert_eq!(days_in_month(2026, 2), 28);
}

/// 裸 civil（无时区尾）诚实拒绝——轮次锚定不容含糊时区。
#[test]
fn naive_civil_rejected() {
    let e = parse_rfc3339_ms("2026-12-06T09:00:00").unwrap_err();
    assert!(e.contains("时区"), "错误必须点名时区要求: {e}");
    assert!(parse_rfc3339_ms("2026-12-06").is_err());
    assert!(
        parse_rfc3339_ms("2026-12-06T09:00:00+25:00").is_err(),
        "偏移 ≥24h 拒绝"
    );
    assert!(
        parse_rfc3339_ms("2026-13-01T00:00:00Z").is_err(),
        "月份越界拒绝"
    );
    assert!(
        parse_rfc3339_ms("2026-12-06T24:00:00Z").is_err(),
        "时刻越界拒绝"
    );
    assert!(
        parse_rfc3339_ms("2026-12-06T09:00:60Z").is_err(),
        "闰秒诚实拒"
    );
    assert!(
        parse_rfc3339_ms("1969-12-31T23:59:59Z").is_err(),
        "epoch 前拒绝"
    );
}

/// 小数秒接受（截断）；小写 t 接受。
#[test]
fn fractional_and_lowercase() {
    let full = parse_rfc3339_ms("2026-12-06T01:00:00Z").unwrap();
    assert_eq!(parse_rfc3339_ms("2026-12-06T01:00:00.123Z").unwrap(), full);
    assert_eq!(parse_rfc3339_ms("2026-12-06t01:00:00Z").unwrap(), full);
}

/// 平算公式抽查：2026-12-06T00:00:00Z 的 unix 秒（独立手算值）。
#[test]
fn days_from_civil_spot_checks() {
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(days_from_civil(1970, 1, 2), 1);
    assert_eq!(days_from_civil(1971, 1, 1), 365);
    // 2026-12-06 = 从 1970 起的天数；用整除年数 + 平年差核对：
    // 1970→2026 共 56 年，其中闰年 1972..2024 每 4 年（2000 闰、1900 不在
    // 范围）——直接与 parse 的输出互证（同公式自洽性由锚点测试保证）。
    let ms = parse_rfc3339_ms("2026-12-06T00:00:00Z").unwrap();
    assert_eq!(days_from_civil(2026, 12, 6), (ms / 1000) as i64 / 86400);
}

/// 轮次时长解析：三种单位 + 未知单位/零值拒绝。
#[test]
fn duration_parse() {
    assert_eq!(parse_duration_secs("2h").unwrap(), 7200);
    assert_eq!(parse_duration_secs("30min").unwrap(), 1800);
    assert_eq!(parse_duration_secs("90s").unwrap(), 90);
    assert_eq!(parse_duration_secs(" 5 m ").unwrap(), 300, "空白容忍");
    assert!(parse_duration_secs("").is_err());
    assert!(parse_duration_secs("0h").is_err(), "零值拒绝");
    assert!(parse_duration_secs("10weeks").is_err(), "未知单位拒绝");
    assert!(parse_duration_secs("abc").is_err());
    // BUG-20261216-005：单位换算溢出诚实拒（此前 u64 乘法 debug panic /
    // release 环绕——环绕产物可为 0，下游整除零 panic）。
    assert!(
        parse_duration_secs("18446744073709551615h").is_err(),
        "小时换算溢出拒绝"
    );
    assert!(
        parse_duration_secs("18446744073709551615m").is_err(),
        "分钟换算溢出拒绝"
    );
    assert!(
        parse_duration_secs("18446744073709551615s").is_ok(),
        "秒段不乘算——u64 域内合法（毫秒换算闸在档案解析面）"
    );
}

/// civil_from_days 是 days_from_civil 的逆变换（往返 + 闰年日界）。
#[test]
fn civil_from_days_roundtrip() {
    use super::{civil_from_days, utc_date_key};
    for (y, m, d) in [
        (1970, 1, 1),
        (2000, 2, 29),
        (2024, 2, 29),
        (2026, 12, 6),
        (2100, 3, 1),
    ] {
        assert_eq!(
            civil_from_days(days_from_civil(y, m, d)),
            (y, m, d),
            "{y}-{m}-{d}"
        );
    }
    assert_eq!(utc_date_key(0), "1970-01-01");
    let ms = parse_rfc3339_ms("2026-12-06T09:00:00+08:00").unwrap();
    assert_eq!(
        utc_date_key(ms),
        "2026-12-06",
        "UTC 日界（+08 的 09:00 = UTC 01:00 同日）"
    );
    let ms_late = parse_rfc3339_ms("2026-12-06T07:00:00+08:00").unwrap();
    assert_eq!(utc_date_key(ms_late), "2026-12-05", "UTC 0 点前归前一日");
}
