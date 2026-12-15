//! 赛制档案 schema v1——「机制在引擎，语义在档案」的数据面。
//!
//! 档案是纯数据文件（`<config>/profiles/<profile_id>.json`），引擎零赛制
//! 假设；换档案 = 换赛制，不改代码。引擎按键消费的只有四处（其余全透传）：
//! `environment["扫描根默认"]`（scan_start 根目录）、
//! `environment["排除目录"]`（扫描排除前缀）、`scoring.round`（开赛时刻
//! 锚点 + 轮次时长——轮次卡数据源）、`terminology`（页面/研判用语，验收
//! §七.4 的「同一引擎不同术语」维）。actions 是透传数据（P1 零消费点；
//! 未来分档映射只能收紧不能放宽，方向单向硬约束见上位计划 §5.2.3）。
//!
//! 档案 id 词表 = 工具裸名同款 `[a-z0-9_-]+` ≤64（profile_id 进文件名，
//! 文件系统安全先于展示；显示名走可选 `title`）。注册表
//! `profiles/registry.json` 可选，唯一键 `default_profile_id`——
//! scan_start 缺省 profile_id 的解析指针（收口记录 #20）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::timeutil::{parse_duration_secs, parse_rfc3339_ms};

/// 档案版本（本引擎认识的版本；不认识的诚实拒绝——schema 演进缝）。
pub const PROFILE_VERSION: u32 = 1;

const REGISTRY_FILE: &str = "registry.json";

/// 轮次锚点（开赛时刻 + 轮次时长——scoring.round 的解析产物）。
#[derive(Debug, Clone, PartialEq)]
pub struct RoundAnchor {
    pub start_ms: u64,
    pub duration_secs: u64,
    /// 原始串（透传展示，审计可回查）。
    pub raw_start: String,
    pub raw_duration: String,
}

impl RoundAnchor {
    /// 当前轮次（1 起）。None = 未开赛（now < start）。
    pub fn current_round(&self, at_ms: u64) -> Option<u64> {
        if at_ms < self.start_ms {
            return None;
        }
        Some((at_ms - self.start_ms) / (self.duration_secs * 1000) + 1)
    }

    /// 下一轮边界毫秒（None = 未开赛；开赛后恒有）。
    pub fn next_boundary_ms(&self, at_ms: u64) -> Option<u64> {
        let round = self.current_round(at_ms)?;
        Some(self.start_ms + round * self.duration_secs * 1000)
    }

    /// 第 round 轮的轮首毫秒（round ≥ 1）。
    pub fn round_start_ms(&self, round: u64) -> u64 {
        self.start_ms + (round - 1) * self.duration_secs * 1000
    }

    /// 维护窗口避让：发车偏移落窗口内 → 推迟到窗口尾（同轮内补发语义）。
    /// 无窗口 = 原偏移原样返回。
    pub fn fire_offset_secs(&self, offset_secs: u64, m: Option<&MaintenanceWindow>) -> u64 {
        match m {
            None => offset_secs,
            Some(w) => {
                let w_start = w.offset_secs;
                let w_end = w.offset_secs + w.duration_secs;
                if offset_secs >= w_start && offset_secs < w_end {
                    w_end
                } else {
                    offset_secs
                }
            }
        }
    }
}

/// 维护窗口（scoring.round.maintenance——轮内锚定：窗口起点 = 轮边界 +
/// 轮内偏移；窗口内不发车，发车点落窗推迟到窗口尾）。缺省无窗口。
#[derive(Debug, Clone, PartialEq)]
pub struct MaintenanceWindow {
    /// 轮内偏移秒。
    pub offset_secs: u64,
    /// 窗口时长秒。
    pub duration_secs: u64,
}

/// 解析后的赛制档案。
#[derive(Debug, Clone)]
pub struct Profile {
    /// 档案 schema 版本（schema 演进语义锚点——消费在批次二档案管理面）。
    #[allow(dead_code)]
    pub profile_version: u32,
    pub profile_id: String,
    pub title: Option<String>,
    /// 环境假设（透传）。
    pub environment: serde_json::Value,
    /// 得分语义五段（透传——P1 零得分路径，批次二起按键消费）。
    #[allow(dead_code)]
    pub scoring: serde_json::Value,
    /// 允许动作边界（透传——P1 零消费点；分档映射批次三起）。
    #[allow(dead_code)]
    pub actions: serde_json::Value,
    /// 页面术语映射（研判档案段/页面用语）。
    pub terminology: BTreeMap<String, String>,
    // ---- 引擎按键消费的解析产物 ----
    /// environment["扫描根默认"]（正斜杠归一；None = 档案未声明 → scan_start 诚实拒）。
    pub scan_root_default: Option<String>,
    /// environment["排除目录"]（排除前缀，正斜杠 + 尾斜杠归一）。
    pub exclude_prefixes: Vec<String>,
    /// environment["得分物路径"]（占位符 {flag_dir} 解析源；None = 未声明）。
    pub flag_dir_hint: Option<String>,
    /// scoring.round 锚点（None = 档案未声明轮次结构）。
    pub round: Option<RoundAnchor>,
    /// scoring.round.maintenance 维护窗口（None = 无窗口——发车点不避让）。
    pub maintenance: Option<MaintenanceWindow>,
}

/// 档案 JSON 解析 + 校验（fail-loud：坏档案必须被人看见，不静默降默认）。
pub fn parse_profile(raw: &str, source_name: &str) -> Result<Profile, String> {
    let v: serde_json::Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("档案 {source_name} JSON 解析失败: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| format!("档案 {source_name} 必须是 JSON 对象"))?;
    let version = obj
        .get("profile_version")
        .and_then(|x| x.as_u64())
        .ok_or_else(|| format!("档案 {source_name} 缺 profile_version"))?;
    if version != PROFILE_VERSION as u64 {
        return Err(format!(
            "档案 {source_name} profile_version={version}：本引擎只认 v{PROFILE_VERSION}（schema 演进缝——不认识的版本诚实拒绝）"
        ));
    }
    let profile_id = obj
        .get("profile_id")
        .and_then(|x| x.as_str())
        .ok_or_else(|| format!("档案 {source_name} 缺 profile_id"))?;
    crate::native_plugin::validate_bare_name(profile_id).map_err(|e| {
        format!("档案 {source_name} profile_id 非法（进文件名，词表 [a-z0-9_-]）: {e}")
    })?;
    let title = obj
        .get("title")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());

    let environment = obj
        .get("environment")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if !environment.is_null() && !environment.is_object() {
        return Err(format!("档案 {source_name} environment 必须是对象"));
    }
    let scoring = obj
        .get("scoring")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if !scoring.is_null() && !scoring.is_object() {
        return Err(format!("档案 {source_name} scoring 必须是对象"));
    }
    let actions = obj
        .get("actions")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if !actions.is_null() && !actions.is_object() {
        return Err(format!("档案 {source_name} actions 必须是对象"));
    }

    // terminology：字符串 → 字符串平表。
    let mut terminology = BTreeMap::new();
    if let Some(t) = obj.get("terminology") {
        let t = t
            .as_object()
            .ok_or_else(|| format!("档案 {source_name} terminology 必须是对象"))?;
        for (k, val) in t {
            let s = val
                .as_str()
                .ok_or_else(|| format!("档案 {source_name} terminology[{k}] 必须是字符串"))?;
            terminology.insert(k.clone(), s.to_string());
        }
    }

    // 环境按键消费：扫描根默认 + 排除目录 + 得分物路径（动作/契约占位符
    // {flag_dir} 的解析源——缺席 = 占位符原样保留）。
    let scan_root_default = environment
        .get("扫描根默认")
        .and_then(|x| x.as_str())
        .map(|s| s.replace('\\', "/"));
    let flag_dir_hint = environment
        .get("得分物路径")
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut exclude_prefixes = Vec::new();
    if let Some(list) = environment.get("排除目录") {
        let arr = list
            .as_array()
            .ok_or_else(|| format!("档案 {source_name} environment.排除目录 必须是字符串数组"))?;
        for item in arr {
            let s = item.as_str().ok_or_else(|| {
                format!("档案 {source_name} environment.排除目录 条目必须是字符串")
            })?;
            exclude_prefixes.push(normalize_exclude_prefix(s));
        }
    }

    // 轮次锚点：round 段两键要么齐备要么全缺（半配 = 档案破损，诚实拒）。
    let round = match scoring.get("round") {
        None | Some(serde_json::Value::Null) => None,
        Some(r) => {
            let r = r
                .as_object()
                .ok_or_else(|| format!("档案 {source_name} scoring.round 必须是对象"))?;
            let raw_start = r
                .get("开赛时刻")
                .and_then(|x| x.as_str())
                .ok_or_else(|| format!("档案 {source_name} scoring.round 缺 开赛时刻"))?
                .to_string();
            let raw_duration = r
                .get("轮次时长")
                .and_then(|x| x.as_str())
                .ok_or_else(|| format!("档案 {source_name} scoring.round 缺 轮次时长"))?
                .to_string();
            let start_ms =
                parse_rfc3339_ms(&raw_start).map_err(|e| format!("档案 {source_name}: {e}"))?;
            let duration_secs = parse_duration_secs(&raw_duration)
                .map_err(|e| format!("档案 {source_name}: {e}"))?;
            // BUG-20261216-005：ms 换算溢出闸——消费侧 duration_secs*1000 环绕
            // 成 0 = current_round 整除零 panic；解析面诚实拒。
            duration_secs.checked_mul(1000).ok_or_else(|| {
                format!(
                    "档案 {source_name} scoring.round.轮次时长过大（毫秒换算溢出）: {raw_duration}"
                )
            })?;
            Some(RoundAnchor {
                start_ms,
                duration_secs,
                raw_start,
                raw_duration,
            })
        }
    };

    // 维护窗口：round 段可选 maintenance（半配 = 档案破损诚实拒；缺席/null
    // = 无窗口）。两键均收数字秒或时长串（"300s"/"5m"——与轮次时长同解析）。
    let maintenance = match round
        .as_ref()
        .and_then(|_| scoring.get("round"))
        .map(|r| r.get("maintenance"))
    {
        None | Some(None) | Some(Some(serde_json::Value::Null)) => None,
        Some(Some(m)) => {
            let m = m.as_object().ok_or_else(|| {
                format!("档案 {source_name} scoring.round.maintenance 必须是对象")
            })?;
            let off_v = m.get("轮内偏移").ok_or_else(|| {
                format!("档案 {source_name} scoring.round.maintenance 缺 轮内偏移")
            })?;
            let dur_v = m.get("窗口时长").ok_or_else(|| {
                format!("档案 {source_name} scoring.round.maintenance 缺 窗口时长")
            })?;
            let offset_secs = parse_secs_value(off_v, source_name, "maintenance.轮内偏移")?;
            let duration_secs = parse_secs_value(dur_v, source_name, "maintenance.窗口时长")?;
            if duration_secs == 0 {
                return Err(format!(
                    "档案 {source_name} scoring.round.maintenance 窗口时长必须为正"
                ));
            }
            // BUG-20261216-005：偏移/窗长溢出闸——fire_at = 轮首 + offset*1000
            // 与 w_end = offset + duration 环绕错算；解析面诚实拒。
            offset_secs.checked_mul(1000).ok_or_else(|| {
                format!("档案 {source_name} scoring.round.maintenance.轮内偏移过大（毫秒换算溢出）")
            })?;
            offset_secs.checked_add(duration_secs).ok_or_else(|| {
                format!("档案 {source_name} scoring.round.maintenance 偏移+窗长溢出")
            })?;
            Some(MaintenanceWindow {
                offset_secs,
                duration_secs,
            })
        }
    };

    Ok(Profile {
        profile_version: version as u32,
        profile_id: profile_id.to_string(),
        title,
        environment,
        scoring,
        actions,
        terminology,
        scan_root_default,
        flag_dir_hint,
        exclude_prefixes,
        round,
        maintenance,
    })
}

/// 维护窗口秒值解析（数字 = 秒；字符串 = 时长形态走 parse_duration_secs）。
fn parse_secs_value(v: &serde_json::Value, source_name: &str, key: &str) -> Result<u64, String> {
    match v {
        serde_json::Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| format!("档案 {source_name} scoring.round.{key} 必须是非负整数秒: {n}")),
        serde_json::Value::String(s) => parse_duration_secs(s)
            .map_err(|e| format!("档案 {source_name} scoring.round.{key}: {e}")),
        _ => Err(format!(
            "档案 {source_name} scoring.round.{key} 必须是秒数（数字或 \"300s\"/\"5m\" 形态）"
        )),
    }
}

/// 排除前缀归一：反斜杠转正斜杠、去头斜杠、保尾斜杠（前缀语义）。
/// 空串归一为 `/`（相对路径永不以 / 开头 → 等价失效，保守不排除一切；
/// 直接排除一切几乎必是笔误）。
pub fn normalize_exclude_prefix(s: &str) -> String {
    let mut t = s.trim().replace('\\', "/");
    while t.starts_with('/') {
        t.remove(0);
    }
    if t.is_empty() {
        return "/".to_string();
    }
    if !t.ends_with('/') {
        t.push('/');
    }
    t
}

/// 相对路径是否落在排除前缀内。
pub fn is_excluded(rel: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|p| rel.starts_with(p.as_str()))
}

/// 档案注册表（`<config>/profiles/` 目录扫描 + 可选默认指针）。
#[derive(Debug, Clone)]
pub struct ProfileRegistry {
    dir: PathBuf,
}

impl ProfileRegistry {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            dir: config_dir.join("profiles"),
        }
    }

    /// 默认档案指针（registry.json 的 default_profile_id；缺席/损坏 = None）。
    /// registry.json 本身损坏不炸注册表（指针缺席 → 多档案时 scan_start 要求
    /// 显式 profile_id——诚实报错优于猜默认）。
    pub fn default_pointer(&self) -> Option<String> {
        let raw = std::fs::read_to_string(self.dir.join(REGISTRY_FILE)).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        v.get("default_profile_id")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
    }

    /// 列出全部档案（按文件名字典序——read_dir 结果显式排序，跨平台稳定）。
    /// 单个档案破损 = 整次列举失败（fail-loud：坏档案必须被人看见）。
    pub fn list(&self) -> Result<Vec<Profile>, String> {
        let rd = std::fs::read_dir(&self.dir)
            .map_err(|e| format!("档案目录读取失败 {}: {e}", self.dir.display()))?;
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json") && n != REGISTRY_FILE)
            .collect();
        names.sort();
        let mut out = Vec::new();
        for n in names {
            let raw = std::fs::read_to_string(self.dir.join(&n))
                .map_err(|e| format!("档案 {n} 读取失败: {e}"))?;
            out.push(parse_profile(&raw, &n)?);
        }
        Ok(out)
    }

    /// 解析 scan_start 的目标档案：显式 profile_id > 默认指针 > 唯一档案。
    /// 多档案且无指针且无显式 id = 诚实拒（不猜）。id 先过 check_id 单点闸
    /// （BUG-20261214-015——caller id 禁穿越/绝对路径 join）。
    pub fn resolve(&self, profile_id: Option<&str>) -> Result<Profile, String> {
        if let Some(id) = profile_id {
            let path = crate::store::id_path(&self.dir, id, ".json", "赛制档案")?;
            let raw =
                std::fs::read_to_string(path).map_err(|e| format!("档案 {id} 读取失败: {e}"))?;
            return parse_profile(&raw, &format!("{id}.json"));
        }
        if let Some(id) = self.default_pointer() {
            let path = crate::store::id_path(&self.dir, &id, ".json", "默认档案")?;
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("默认档案 {id} 读取失败: {e}"))?;
            return parse_profile(&raw, &format!("{id}.json"));
        }
        let all = self.list()?;
        match all.len() {
            1 => Ok(all.into_iter().next().expect("len==1")),
            0 => Err("无可用赛制档案（profiles/ 目录为空）——先落档案数据文件".to_string()),
            _ => Err(format!(
                "存在 {} 份档案且无默认档案指针（profiles/registry.json 的 default_profile_id）——scan_start 需显式 profile_id",
                all.len()
            )),
        }
    }
}

/// 研判提示词的档案段（机械渲染——赛制语境：显示名/术语表/环境假设摘要）。
/// 零 LLM 参与，产出确定性文本。
pub fn profile_segment(profile: &Profile) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "赛制档案: {}",
        profile.title.as_deref().unwrap_or(&profile.profile_id)
    ));
    if !profile.terminology.is_empty() {
        let mut terms = Vec::new();
        for (k, v) in &profile.terminology {
            terms.push(format!("{k}={v}"));
        }
        lines.push(format!("术语表: {}", terms.join("; ")));
    }
    for key in ["目标形态", "平台约定"] {
        if let Some(s) = profile.environment.get(key).and_then(|x| x.as_str()) {
            lines.push(format!("{key}: {s}"));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests;
