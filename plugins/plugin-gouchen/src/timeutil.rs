//! 时间工具——最小自造 RFC3339 解析 + unix 毫秒。
//!
//! 零重量级时间依赖纪律（standalone 插件依赖面最小化）：开赛时刻解析只
//! 认**带时区**的 RFC3339 形态（裸 civil 日期无时区语义，诚实拒绝——轮次
//! 锚定容不得半点含糊，配运维注记：操作机 NTP 对时）。日期→epoch 换算
//! 用公历天数公式（ well-known 平算法），全分支带单测钉死。

use std::time::{SystemTime, UNIX_EPOCH};

/// 当前 unix 毫秒（SystemTime 倒流 = 0，诚实钳位）。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 公历日期 → 自 1970-01-01 起的天数（平算法，month ∈ 1..=12）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (m + 9) % 12; // [0, 11]（3 月 = 0）
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// 自 1970-01-01 起的天数 → 公历日期（平算法逆变换——用量日界键渲染）。
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// UTC 日期键（`YYYY-MM-DD`——用量账本日界；UTC 日界零 DST 歧义）。
pub fn utc_date_key(ms: u64) -> String {
    let (y, m, d) = civil_from_days((ms / 86_400_000) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// 当月天数（平年/闰年）。
fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// 解析带时区的 RFC3339 形态为 unix 毫秒。
///
/// 接受：`YYYY-MM-DDTHH:MM:SS` + 时区尾（`Z`/`z`/`±HH:MM`/`±HHMM`）；
/// 小数秒允许出现但**毫秒以下截断**（诚实注记：解析不四舍五入）。
/// 拒绝：裸 civil（无时区）、越界字段（月 1..=12 / 日按月长 / 时 <24 /
/// 分秒 <60）、偏移 ≥24h。错误信息点名形态要求（fail-loud 可修）。
pub fn parse_rfc3339_ms(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let bad = |why: &str| -> String {
        format!("开赛时刻解析失败（{why}）：要求 RFC3339 带时区形态，如 2026-12-06T09:00:00+08:00")
    };
    // 日期段固定 10 字符：YYYY-MM-DD。
    if s.len() < 19 {
        return Err(bad("长度不足"));
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return Err(bad("日期/分隔符形态"));
    }
    if b[13] != b':' || b[16] != b':' {
        return Err(bad("时刻分隔符形态"));
    }
    let num = |r: std::ops::Range<usize>| -> Result<i64, String> {
        s[r.clone()]
            .parse::<i64>()
            .map_err(|_| format!("数字段非法: {}", &s[r]))
    };
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;
    if !(1..=12).contains(&month) {
        return Err(bad(&format!("月份越界 {month}")));
    }
    if day < 1 || day > days_in_month(year, month) {
        return Err(bad(&format!("日期越界 {year}-{month:02}-{day:02}")));
    }
    if hour >= 24 || minute >= 60 || second >= 60 {
        return Err(bad(&format!(
            "时刻越界 {hour:02}:{minute:02}:{second:02}（闰秒不支持）"
        )));
    }
    // 小数秒（允许但截断到毫秒以下丢弃——只影响展示精度不影响轮次锚定）。
    let mut rest = &s[19..];
    if rest.starts_with('.') {
        let frac_end = rest[1..]
            .find(|c: char| !c.is_ascii_digit())
            .map(|i| i + 1)
            .unwrap_or(rest.len());
        rest = &rest[frac_end..];
    }
    // 时区尾。
    let offset_secs: i64 = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first() {
                Some(b'+') => 1i64,
                Some(b'-') => -1i64,
                _ => return Err(bad("缺时区尾（Z 或 ±HH:MM）——裸 civil 时刻无时区语义")),
            };
            let tz = &rest[1..];
            let parse_part = |r: std::ops::Range<usize>, what: &str| -> Result<i64, String> {
                tz[r].parse::<i64>().map_err(|_| bad(what))
            };
            let (hh, mm) = match tz.len() {
                5 if tz.as_bytes()[2] == b':' => (
                    parse_part(0..2, "时区时非法")?,
                    parse_part(3..5, "时区分非法")?,
                ),
                4 => (
                    parse_part(0..2, "时区时非法")?,
                    parse_part(2..4, "时区分非法")?,
                ),
                _ => return Err(bad("时区尾形态（±HH:MM 或 ±HHMM）")),
            };
            if hh >= 24 || mm >= 60 {
                return Err(bad("时区偏移越界（≥24h）"));
            }
            sign * (hh * 3600 + mm * 60)
        }
    };
    let days = days_from_civil(year, month, day);
    let epoch_secs = days * 86400 + hour * 3600 + minute * 60 + second - offset_secs;
    if epoch_secs < 0 {
        return Err(bad("早于 1970（epoch 前时刻不受理）"));
    }
    Ok(epoch_secs as u64 * 1000)
}

/// 轮次时长串解析：`Nh` / `Nmin` / `Nm` / `Ns`（正整数），返回秒。
/// 空串/未知单位/非正数诚实报错。
pub fn parse_duration_secs(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let (num, unit) = t.split_at(t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len()));
    let n: u64 = num
        .parse()
        .map_err(|_| format!("轮次时长数字段非法: {t:?}"))?;
    if n == 0 {
        return Err(format!("轮次时长必须为正数: {t:?}"));
    }
    let secs = match unit.trim().to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" => n,
        // BUG-20261216-005：checked_mul——溢出诚实拒（环绕=下游整除零/错算）。
        "m" | "min" | "mins" => n
            .checked_mul(60)
            .ok_or_else(|| format!("轮次时长溢出: {t:?}"))?,
        "h" | "hr" | "hour" | "hours" => n
            .checked_mul(3600)
            .ok_or_else(|| format!("轮次时长溢出: {t:?}"))?,
        other => return Err(format!("轮次时长单位未知: {other:?}（允许 s/min/h）")),
    };
    Ok(secs)
}

#[cfg(test)]
mod tests;
