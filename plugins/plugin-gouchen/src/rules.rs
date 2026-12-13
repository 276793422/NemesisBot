//! 检测规则——三层合并 + 反馈增量第四源 + 匹配与指纹。
//!
//! 合并序（§5.2.5）：通用规则集（`rules/common.json`）→ 面/方向规则集
//! （`rules/<face>/<direction>.json`，首个 `attack/web.json` = webshell
//! 研判包）→ 档案规则增量（`rules/<profile_id>.json`，可选）→ **反馈增量
//! 第四源**（`rules/<face>/<direction>.feedback.json`——操作员反馈机械
//! 写入的伴生文件，不污染手编规则文件；反馈是操作员挣来的检测力，不随
//! 档案切换丢失）。
//!
//! 层别三档：`strong`（强信号——机械直出恶意结论零 LLM）/ `obfuscation`
//! （混淆特征——存疑带进 LLM 研判）/ `whitelist`（降噪——命中即豁免不立
//! 议题）。匹配面四型：content_regex / content_literal / content_md5 /
//! path_prefix（反馈增量用 md5 型；白名单可混用）。
//!
//! `suggestion` 是面语义词表——由面/方向规则文件声明（`suggestions_vocab`），
//! 不硬编码枚举（收口记录 #12）。规则集指纹 = 合并后规则集的 MD5——
//! 规则改版旧结论缓存自动失效（收口记录 #23）。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::model;

/// 层别词表。
pub mod layer {
    pub const STRONG: &str = "strong";
    pub const OBFUSCATION: &str = "obfuscation";
    pub const WHITELIST: &str = "whitelist";
    pub const ALL: [&str; 3] = [STRONG, OBFUSCATION, WHITELIST];
}

/// 匹配型词表。
pub mod match_kind {
    pub const CONTENT_REGEX: &str = "content_regex";
    pub const CONTENT_LITERAL: &str = "content_literal";
    pub const CONTENT_MD5: &str = "content_md5";
    pub const PATH_PREFIX: &str = "path_prefix";
}

/// 单条规则。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rule {
    /// 规则 id（合并后全局唯一；反馈增量的机械 id 形态 `fb-<类>-<指纹8>`）。
    pub id: String,
    pub layer: String,
    #[serde(rename = "match")]
    pub rule_match: RuleMatch,
    /// 语言面（如 php/jsp——提示词语境参考；匹配不按语言门控）。
    #[serde(default)]
    pub languages: Vec<String>,
    /// 建议处置（面语义词表成员；whitelist 层无建议）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 匹配声明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuleMatch {
    /// content_regex | content_literal | content_md5 | path_prefix。
    pub kind: String,
    /// 模式/字面量/指纹/前缀。
    pub value: String,
    /// 忽略大小写（literal 与 regex 有效）。
    #[serde(default)]
    pub ignore_case: bool,
}

/// 规则文件落盘形态。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleFile {
    pub rule_version: u32,
    /// 面语义词表（建议处置枚举——由面/方向规则文件声明；可省）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestions_vocab: Option<Vec<String>>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

/// 编译后的单条规则（regex 预编译——匹配期零解析）。
#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub rule: Rule,
    regex: Option<regex::Regex>,
    literal: Option<String>,
}

impl CompiledRule {
    /// 规则是否命中（content 已算好 md5；rel 为正斜杠相对路径）。
    pub fn hits(&self, rel: &str, md5_hex: &str, content: &str) -> bool {
        match self.rule.rule_match.kind.as_str() {
            match_kind::CONTENT_REGEX => self.regex.as_ref().is_some_and(|re| re.is_match(content)),
            match_kind::CONTENT_LITERAL => self.literal.as_ref().is_some_and(|lit| {
                if self.rule.rule_match.ignore_case {
                    content.to_lowercase().contains(&lit.to_lowercase())
                } else {
                    content.contains(lit.as_str())
                }
            }),
            match_kind::CONTENT_MD5 => self.rule.rule_match.value.eq_ignore_ascii_case(md5_hex),
            match_kind::PATH_PREFIX => {
                let p = &self.rule.rule_match.value;
                let p = p.trim_end_matches('/');
                rel == p || rel.starts_with(&format!("{p}/"))
            }
            _ => false,
        }
    }

    /// 首个命中行号 + 片段（content 型规则的证据采集；无命中/非 content 型 = None）。
    pub fn first_hit_evidence(&self, content: &str, snippet_cap: usize) -> Option<(u64, String)> {
        let hit_byte = match self.rule.rule_match.kind.as_str() {
            match_kind::CONTENT_REGEX => self.regex.as_ref()?.find(content)?.start(),
            match_kind::CONTENT_LITERAL => {
                let lit = self.literal.as_ref()?;
                if self.rule.rule_match.ignore_case {
                    let hay = content.to_lowercase();
                    let needle = lit.to_lowercase();
                    let lower_pos = hay.find(&needle)?;
                    // 小写副本的命中位置映射回原文可能落在多字节字符中间——
                    // 边界非法就放弃证据行（不猜）。
                    if !content.is_char_boundary(lower_pos) {
                        return None;
                    }
                    lower_pos
                } else {
                    content.find(lit)?
                }
            }
            _ => return None,
        };
        Some((
            line_of(content, hit_byte),
            snippet_of(content, hit_byte, snippet_cap),
        ))
    }
}

fn floor_boundary(content: &str, mut pos: usize) -> usize {
    while pos > 0 && !content.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn line_of(content: &str, byte_pos: usize) -> u64 {
    let safe = floor_boundary(content, byte_pos.min(content.len()));
    1 + content[..safe].bytes().filter(|&b| b == b'\n').count() as u64
}

fn snippet_of(content: &str, byte_pos: usize, cap: usize) -> String {
    let start = floor_boundary(content, byte_pos.min(content.len()));
    let mut end = (start + cap).min(content.len());
    while end > start && !content.is_char_boundary(end) {
        end -= 1;
    }
    content[start..end].trim().to_string()
}

/// 合并后的规则集（编译 + 指纹 + 词表）。
#[derive(Debug, Clone)]
pub struct MergedRules {
    /// 合并序规则列表（common → face/direction → profile → feedback）。
    pub compiled: Vec<CompiledRule>,
    /// 面语义词表（建议处置枚举）。
    pub vocab: Vec<String>,
    /// 规则集指纹（缓存失效语义）。
    pub fingerprint: String,
    /// 参与合并的源文件名（审计）——批次二规则管理面消费（路径清单
    /// 单一真相源是 rule_sources()，本字段随合并产物走）。
    #[allow(dead_code)]
    pub sources: Vec<String>,
}

impl MergedRules {
    pub fn whitelist_hit(&self, rel: &str, md5_hex: &str, content: &str) -> bool {
        self.compiled
            .iter()
            .filter(|c| c.rule.layer == layer::WHITELIST)
            .any(|c| c.hits(rel, md5_hex, content))
    }

    /// 强信号命中（直出语义的触发器）。
    pub fn strong_hit(&self, rel: &str, md5_hex: &str, content: &str) -> Option<&CompiledRule> {
        self.compiled
            .iter()
            .find(|c| c.rule.layer == layer::STRONG && c.hits(rel, md5_hex, content))
    }

    /// 混淆特征命中（带进 LLM 的候选）。
    pub fn obfuscation_hit(
        &self,
        rel: &str,
        md5_hex: &str,
        content: &str,
    ) -> Option<&CompiledRule> {
        self.compiled
            .iter()
            .find(|c| c.rule.layer == layer::OBFUSCATION && c.hits(rel, md5_hex, content))
    }
}

/// 规则文件解析 + 校验（fail-loud）。
pub fn parse_rule_file(raw: &str, source_name: &str) -> Result<RuleFile, String> {
    let f: RuleFile = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("规则文件 {source_name} JSON 解析失败: {e}"))?;
    if f.rule_version == 0 {
        return Err(format!("规则文件 {source_name} rule_version 必须 ≥1"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for r in &f.rules {
        if r.id.is_empty() || r.id.len() > 64 {
            return Err(format!(
                "规则文件 {source_name} 规则 id 长度越界: {:?}",
                r.id
            ));
        }
        if !layer::ALL.contains(&r.layer.as_str()) {
            return Err(format!(
                "规则文件 {source_name} 规则 {} 层别非法: {:?}（允许 strong|obfuscation|whitelist）",
                r.id, r.layer
            ));
        }
        if !matches!(
            r.rule_match.kind.as_str(),
            match_kind::CONTENT_REGEX
                | match_kind::CONTENT_LITERAL
                | match_kind::CONTENT_MD5
                | match_kind::PATH_PREFIX
        ) {
            return Err(format!(
                "规则文件 {source_name} 规则 {} 匹配型非法: {:?}",
                r.id, r.rule_match.kind
            ));
        }
        if r.rule_match.value.is_empty() {
            return Err(format!("规则文件 {source_name} 规则 {} 匹配值为空", r.id));
        }
        if r.layer != layer::WHITELIST && r.suggestion.is_none() {
            return Err(format!(
                "规则文件 {source_name} 规则 {} 缺 suggestion（非白名单规则必须声明建议处置——面语义在数据文件）",
                r.id
            ));
        }
        if !seen.insert(r.id.clone()) {
            return Err(format!("规则文件 {source_name} 规则 id 重复: {}", r.id));
        }
    }
    Ok(f)
}

/// 四源合并 + 编译 + 指纹（入参按合并序；单源破损 = 整体失败，fail-loud）。
pub fn merge(files: &[(String, RuleFile)]) -> Result<MergedRules, String> {
    let mut compiled = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut vocab: Vec<String> = Vec::new();
    let mut sources = Vec::new();
    for (name, f) in files {
        sources.push(name.clone());
        if vocab.is_empty()
            && let Some(v) = &f.suggestions_vocab
        {
            vocab = v.clone();
        }
        for r in &f.rules {
            if !seen.insert(r.id.clone()) {
                return Err(format!(
                    "规则 id 跨文件重复: {}（先见于后续文件 {name}）",
                    r.id
                ));
            }
            let regex = if r.rule_match.kind == match_kind::CONTENT_REGEX {
                let pat = if r.rule_match.ignore_case {
                    format!("(?i){}", &r.rule_match.value)
                } else {
                    r.rule_match.value.clone()
                };
                Some(
                    regex::Regex::new(&pat)
                        .map_err(|e| format!("规则 {} 正则编译失败: {e}", r.id))?,
                )
            } else {
                None
            };
            let literal = if r.rule_match.kind == match_kind::CONTENT_LITERAL {
                Some(r.rule_match.value.clone())
            } else {
                None
            };
            compiled.push(CompiledRule {
                rule: r.clone(),
                regex,
                literal,
            });
        }
    }
    // 指纹：合并序规则集的规范化 JSON MD5（id/层别/匹配/建议全在内——
    // 任何成员变化都换指纹，缓存自动失效）。
    let canon = serde_json::to_string(&files.iter().map(|(_, f)| f).collect::<Vec<_>>())
        .map_err(|e| format!("规则集规范化失败: {e}"))?;
    let fingerprint = model::md5_hex(canon.as_bytes());
    Ok(MergedRules {
        compiled,
        vocab,
        fingerprint,
        sources,
    })
}

/// 四源合并路径布局（face=attack / direction=web 时）：
/// common.json → attack/web.json → <profile_id>.json → attack/web.feedback.json
pub fn rule_sources(
    config_dir: &Path,
    profile_id: &str,
    face: &str,
    direction: &str,
) -> Vec<PathBuf> {
    let base = config_dir.join("rules");
    vec![
        base.join("common.json"),
        base.join(face).join(format!("{direction}.json")),
        base.join(format!("{profile_id}.json")),
        base.join(face).join(format!("{direction}.feedback.json")),
    ]
}

/// 反馈增量条目（机械写入形态）。`suggestion` 来自调用面（议题既有建议或
/// 面词表首选——不在本函数硬编码面语义）。
pub fn feedback_rule(
    kind_whitelist: bool,
    md5_hex: &str,
    suggestion: Option<String>,
    note: &str,
) -> Rule {
    let short = &md5_hex[..8.min(md5_hex.len())];
    Rule {
        id: if kind_whitelist {
            format!("fb-wl-{short}")
        } else {
            format!("fb-strong-{short}")
        },
        layer: if kind_whitelist {
            layer::WHITELIST.to_string()
        } else {
            layer::STRONG.to_string()
        },
        rule_match: RuleMatch {
            kind: match_kind::CONTENT_MD5.to_string(),
            value: md5_hex.to_string(),
            ignore_case: false,
        },
        languages: Vec::new(),
        suggestion: if kind_whitelist { None } else { suggestion },
        note: Some(note.to_string()),
    }
}

/// 向反馈伴生文件追加一条机械规则（读改写整文件；同 id 幂等——重复反馈
/// 不重复追加）。文件缺席 = 从种子形态创建。
pub fn append_feedback_rule(path: &Path, rule: Rule) -> Result<(), String> {
    let mut file = match std::fs::read_to_string(path) {
        Ok(raw) if !raw.trim().is_empty() => parse_rule_file(&raw, &path.display().to_string())
            .map_err(|e| format!("反馈规则文件破损（需人工修复）: {e}"))?,
        _ => RuleFile {
            rule_version: 1,
            suggestions_vocab: None,
            notes: Some("操作员反馈增量（机械写入伴生文件；勿手编）".to_string()),
            rules: Vec::new(),
        },
    };
    if file.rules.iter().any(|r| r.id == rule.id) {
        return Ok(()); // 幂等
    }
    file.rules.push(rule);
    let out =
        serde_json::to_string_pretty(&file).map_err(|e| format!("反馈规则序列化失败: {e}"))?;
    std::fs::write(path, out).map_err(|e| format!("反馈规则写盘失败 {}: {e}", path.display()))
}

#[cfg(test)]
mod tests;
