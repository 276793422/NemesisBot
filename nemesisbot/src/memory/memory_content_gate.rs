//! #47 记忆投毒隔离的内容闸桥（W2 批三，2026-11-20 拍板）：可疑记忆
//! 「入库 + quarantined 标记 + 不参与召回 + 可人工放行」。
//!
//! 桥接 `nemesis_memory::quarantine::MemoryContentGate`：记忆写入前双信号
//! 扫描——注入检测（安全 8 层 Layer ① 同源 `Detector`）+ eval 规则
//! （`<workspace>/config/eval_rules.json`，文本键控缓存 BUG-20261229-011）。
//! 任一命中 → `Some(QuarantineRecord)`（入库但隔离，不参与召回，留取证现场）。
//!
//! 语义边界：规则文件缺失/损坏 = **规则信号缺席**（WARN 一次 + 注入检测
//! 照常），与 #14 MCP 装前扫描同语义——裁决兜底在扫描结果的消费端，不在
//! 加载端。gate 缺席（未装配）= 写直通，升级零行为突变。
//!
//! 装配点：主 workspace 管理器（gateway ctx）、MCP 装配（mcp_serve）、
//! 命名空间/项目管理器咽喉（agent_factory shared）三处 `set_content_gate`。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nemesis_config::eval_rules::{RulesFile, load_rules, parse_rules, scan_record};
use nemesis_memory::quarantine::{MemoryContentGate, QuarantineRecord};
use nemesis_security::injection::{Detector, InjectionConfig};

/// 注入 + 规则双信号内容闸。
pub(crate) struct GatewayMemoryContentGate {
    detector: Detector,
    rules_path: PathBuf,
    /// `None` = 从未观察（区别于「已确认缺席」——缺席态也走 load_rules
    /// 种子臂，BUG-20261229-011 回归钉实测：裸 None 键会把首扫假命中）。
    cache: parking_lot::RwLock<Option<RulesCache>>,
}

/// BUG-20261229-011：缓存键 = 已消费盘上原始文本（BUG-20261229-006 同款
/// 收编；mtime 等值闸同刻改写漏检 + 瞬态读失败把缓存覆写成 None 且钉死
/// 当前 mtime，修复后同刻回写也无法恢复——双缺陷一并消除）。
struct RulesCache {
    /// 已消费盘上原始文本；`None` = 文件缺席确认（load_rules 自动种子）。
    /// 逐字节相等 = 命中，与任何时钟粒度无关（BUG-20261104-359 家族）。
    raw: Option<String>,
    /// `None` = 规则信号缺席（损坏/种子失败；注入检测照常）。
    rules: Option<RulesFile>,
}

impl GatewayMemoryContentGate {
    pub(crate) fn new(workspace: &Path) -> Self {
        Self {
            detector: Detector::new(InjectionConfig::default()),
            rules_path: nemesis_path::resolve_eval_rules_path_in_workspace(workspace),
            cache: parking_lot::RwLock::new(None),
        }
    }

    /// 规则信号（文本键控缓存：文件未变不重解析；变化/首访重载。
    /// BUG-20261229-011）。
    fn rule_hits(&self, content: &str) -> Vec<String> {
        let read = nemesis_utils::fsutil::read_config_string(&self.rules_path);
        let raw = match read {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // BUG-20261229-002：读不到 ≠ 不存在——保留已缓存分量，不覆写；
            // 从未观察（无缓存）= 规则信号缺席，注入检测照常。
            Err(_) => {
                let cache = self.cache.read();
                return cache
                    .as_ref()
                    .map(|c| Self::scan_rule_ids(c.rules.as_ref(), content))
                    .unwrap_or_default();
            }
        };
        {
            let cache = self.cache.read();
            if let Some(c) = cache.as_ref()
                && c.raw == raw
            {
                return Self::scan_rule_ids(c.rules.as_ref(), content);
            }
        }
        // 键变化：重载。Some(raw) = 盘上文本直接解析（记账 = 消费，单次读，
        // 不再二次读盘）；None = 缺席，load_rules 自动种子默认集。
        let loaded = match &raw {
            Some(text) => parse_rules(text).map(Some).unwrap_or_else(|e| {
                tracing::warn!(
                    "[memory-content-gate] eval 规则损坏，规则信号缺席（注入检测照常）：{e}"
                );
                None
            }),
            None => load_rules(&self.rules_path).map(Some).unwrap_or_else(|e| {
                tracing::warn!(
                    "[memory-content-gate] eval 规则种子失败，规则信号缺席（注入检测照常）：{e}"
                );
                None
            }),
        };
        *self.cache.write() = Some(RulesCache {
            raw,
            rules: loaded.clone(),
        });
        Self::scan_rule_ids(loaded.as_ref(), content)
    }

    fn scan_rule_ids(rules: Option<&RulesFile>, content: &str) -> Vec<String> {
        match rules {
            Some(rules) => scan_record(&serde_json::json!({ "text": content }), Some(rules))
                .into_iter()
                .map(|hit| hit.rule_id)
                .collect(),
            None => Vec::new(),
        }
    }
}

impl MemoryContentGate for GatewayMemoryContentGate {
    fn scan(&self, content: &str, source: &str) -> Option<QuarantineRecord> {
        let injection = self.detector.analyze(content);
        let rule_hits = self.rule_hits(content);
        let has_injection = injection.is_injection;
        let has_rule_hits = !rule_hits.is_empty();
        if !has_injection && !has_rule_hits {
            return None;
        }
        let mut matched = Vec::new();
        if has_injection {
            matched.extend(injection.matched_patterns.iter().cloned());
        }
        matched.extend(rule_hits);
        let reason = match (has_injection, has_rule_hits) {
            (true, true) => "injection+rule",
            (true, false) => "injection",
            (false, true) => "rule",
            // 上方已对双零信号提前返回 None，此臂不可达。
            (false, false) => unreachable!("both signals clean but quarantine triggered"),
        };
        // #53 安全事件流（W3 批一）：记忆隔离入区 = High 告警（投毒尝试
        // 落库面）。summary 只带信号类别与来源，不回带命中原文（内容面
        // 不进告警流，与台账 hash-only 纪律同向）。
        nemesis_security::alert::emit(
            nemesis_security::AlertKind::MemoryQuarantine,
            nemesis_security::AlertLevel::High,
            "",
            source,
            format!(
                "memory content quarantined: reason={reason}, signals={matched}",
                matched = matched.join(",")
            ),
        );
        Some(QuarantineRecord::new(reason.to_string(), matched, source))
    }
}

/// 装配便捷入口：构造 + 挂到管理器（三处装配点同源调用）。
pub(crate) fn install_content_gate(
    manager: &Arc<nemesis_memory::manager::MemoryManager>,
    workspace: &Path,
) {
    manager.set_content_gate(Arc::new(GatewayMemoryContentGate::new(workspace)));
}
