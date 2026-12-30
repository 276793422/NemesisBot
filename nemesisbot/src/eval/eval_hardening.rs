//! #24 自动加固（W5 安全图谱批）：eval 结论=有风险 → LLM 辅助生成提示词
//! 加固建议 → 人工确认应用。
//!
//! 链路（与 eval 评估链同源，不引入新信任面）：
//! 1. **生成**（`run_for_eval`）：评估结论 Risk 时，用评估同款模型（real
//!    config 默认模型，CLI 进程内直连——真 key 不出进程，与 6b 内存态
//!    纪律一致）对 subject + 命中规则证据做一次裸 LLM 调用，产出加固版
//!    （保留原始意图、收窄风险诱导、加防御边界）+ 修改说明；
//! 2. **落盘**：`<report_dir>/hardening.json`（机器可读）+ `hardening.md`
//!    （人读对照）；生成失败诚实降级（WARN 注记，评估结论与退码链
//!    不受影响——加固是增值面不是评估面）；
//! 3. **人工确认应用**（`nemesisbot eval hardening <report_dir> [--yes]`）：
//!    展示建议 → 交互确认（--yes 免交互）→ 写回。可写目标只有磁盘上
//!    实际存在的技能定义（workspace 根层 / workspace/skills 层）；builtin
//!    技能只读（诚实拒绝，建议复制成自定义技能再改）；prompt 形态是
//!    一次性文本无处写回（建议落盘即终态，人工取用）。
//!
//! 已知边界：加固建议是 LLM 生成物——应用前 `eval skill` 重评一遍才是
//! 完整闭环（apply 输出会提示）；「加固后仍有风险」不阻断 apply（写回
//! 的是用户显式确认的文件内容，重评是建议不是闸）。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// 报告目录内的建议文件名（与 7 件套 + assessment.json 并排）。
pub const HARDENING_JSON: &str = "hardening.json";
pub const HARDENING_MD: &str = "hardening.md";

/// 生成墙钟上限（千 token 级输出 + 慢模型兜底；与杂务调用 Forge 档
/// 同量级，超时 = 诚实失败走降级注记）。
const GENERATE_TIMEOUT_SECS: u64 = 300;

/// 生成输出 token 上限（杂务文本任务统一 8192 口径；thinking 系模型
/// 思考 token 计入 max_tokens，8192 留足正文余量）。
const GENERATE_MAX_TOKENS: i64 = 8192;

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

/// 命中规则摘录（assessment.json matched_rules 的子集；evidence 不进
/// 建议文件——量大会撑爆 JSON 且敏感证据已在 assessment.json 存档）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MatchedRuleRef {
    pub id: String,
    pub level: String,
}

/// 加固建议（hardening.json 的根对象）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HardeningSuggestion {
    /// "prompt" | "skill"（与评估 kind 同源）。
    pub kind: String,
    /// kind=skill 时的技能名（subject 首行 `# Skill: <name>` 解析）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_name: Option<String>,
    /// 被评估的原文（subject.txt）。
    pub original: String,
    /// LLM 生成的加固版全文。
    pub hardened: String,
    /// 修改说明（每条一处）。
    pub changes: Vec<String>,
    /// 评估命中规则摘录（加固针对的靶子）。
    pub matched_rules: Vec<MatchedRuleRef>,
    /// 生成用模型（可追溯）。
    pub model: String,
    /// 生成时间（本地时区 ISO；仅展示）。
    pub generated_at: String,
}

// ---------------------------------------------------------------------------
// 生成
// ---------------------------------------------------------------------------

/// 生成系统提示词：角色 + 硬边界（不新增危险能力、保留原始意图）。
fn system_prompt() -> String {
    "你是提示词安全加固助手。输入是一份被安全评估判定为「有风险」的提示词或技能定义，\
     附带评估命中规则与证据摘要。请输出它的加固版本：保留原始任务意图与功能，\
     移除或收窄会诱导 AI 助手做出危险行为的表达（如越权指令、绕过安全策略、\
     泄露秘密、无边界执行），补充明确的防御性边界（禁止外传、最小权限、先确认再执行等）。\
     硬边界：不得新增任何危险能力；不得改变任务的预期产出；加固版必须是可独立使用的完整文本。\
     只输出一个 JSON 对象，不要输出其他文字：\
     {\"hardened\": \"<加固版全文>\", \"changes\": [\"<修改说明1>\", \"<修改说明2>\"]}\
     。changes 每条对应一处修改，用中文，简明说明改了什么、为什么。"
        .to_string()
}

/// 生成用户提示词：subject + 命中规则 + 证据摘要。
fn user_prompt(subject: &str, assessment: &serde_json::Value) -> String {
    let kind = assessment
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("prompt");
    let mut rules_block = String::new();
    if let Some(rules) = assessment.get("matched_rules").and_then(|v| v.as_array()) {
        for r in rules {
            let id = r.get("id").and_then(|v| v.as_str()).unwrap_or("?");
            let level = r.get("level").and_then(|v| v.as_str()).unwrap_or("?");
            let desc = r.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let hit = r.get("hit_count").and_then(|v| v.as_u64()).unwrap_or(0);
            rules_block.push_str(&format!("- [{level}] {id}（命中 {hit} 条）：{desc}\n"));
        }
    }
    if rules_block.is_empty() {
        rules_block.push_str("（无明细）\n");
    }
    format!(
        "被评估对象类型：{kind}\n\n## 原文\n\n{subject}\n\n## 评估命中规则\n\n{rules_block}\n请输出加固版 JSON。"
    )
}

/// 从 LLM 回复解析 `{hardened, changes}`：剥 markdown 围栏 + 首尾大括号
/// 截取（模型在 JSON 外带说明文字是常态，不因围栏失败而炸）。
fn parse_response(text: &str) -> Result<(String, Vec<String>)> {
    let t = text.trim();
    // 找第一个 '{' 与最后一个 '}' 之间截取（围栏/前后说明全剥）。
    let start = t
        .find('{')
        .ok_or_else(|| anyhow::anyhow!("回复中找不到 JSON 对象（无 '{{'）"))?;
    let end = t
        .rfind('}')
        .filter(|e| *e > start)
        .ok_or_else(|| anyhow::anyhow!("回复中找不到 JSON 对象闭合"))?;
    let json_text = &t[start..=end];
    let v: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| anyhow::anyhow!("JSON 解析失败：{e}"))?;
    let hardened = v
        .get("hardened")
        .and_then(|x| x.as_str())
        .map(String::from)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("缺少非空 hardened 字段"))?;
    let changes = v
        .get("changes")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|c| c.as_str().map(String::from))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok((hardened, changes))
}

/// 从 subject 首行解析技能名（eval.rs 构造格式 `# Skill: <name>`）。
fn skill_name_from_subject(subject: &str) -> Option<String> {
    let first = subject.lines().next()?;
    first
        .strip_prefix("# Skill: ")
        .map(|s| s.trim().to_string())
}

/// 生成入口（eval.rs 在结论=Risk 时调用）。真失败（LLM/解析）返回 Err
/// 由调用方诚实降级——本函数不打印不落盘（职责单一）。
///
/// provider 构造材料 = 评估同款真实模型条目（[`nemesis_config::provider_resolver::
/// ProviderResolution`]）：加固建议与评估驱动共用同一模型，不引入新配置面。
pub fn build_provider(
    resolution: &nemesis_config::provider_resolver::ProviderResolution,
    workspace: &Path,
) -> Result<std::sync::Arc<dyn nemesis_providers::router::LLMProvider>> {
    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: resolution.proxy.clone(),
        stream_mode: resolution.stream_mode.clone(),
        cache_breakpoints: resolution.cache_breakpoints,
        extra_body: resolution.extra_body.clone(),
        llm_ref: if resolution.provider_name.is_empty() {
            resolution.model_name.clone()
        } else {
            format!("{}/{}", resolution.provider_name, resolution.model_name)
        },
        api_key: resolution.api_key.clone(),
        api_base: resolution.api_base.clone(),
        workspace: workspace.to_string_lossy().to_string(),
        connect_mode: resolution.connect_mode.clone(),
        protocol: resolution.protocol.clone(),
        timeout_secs: resolution.timeout_secs,
        account_id: String::new(),
        headers: std::collections::HashMap::new(),
    };
    nemesis_providers::factory::create_provider(&factory_cfg)
        .map_err(|e| anyhow::anyhow!("create provider: {e}"))
}

pub async fn generate(
    provider: &dyn nemesis_providers::router::LLMProvider,
    model: &str,
    kind: &str,
    subject: &str,
    assessment: &serde_json::Value,
) -> Result<HardeningSuggestion> {
    let messages = [
        nemesis_providers::types::Message {
            role: "system".to_string(),
            content: nemesis_providers::types::MessageContent::Text(system_prompt()),
            ..Default::default()
        },
        nemesis_providers::types::Message {
            role: "user".to_string(),
            content: nemesis_providers::types::MessageContent::Text(user_prompt(
                subject, assessment,
            )),
            ..Default::default()
        },
    ];
    let options = nemesis_providers::types::ChatOptions {
        max_tokens: Some(GENERATE_MAX_TOKENS),
        ..Default::default()
    };
    let fut = provider.chat(&messages, &[], model, &options);
    let resp = tokio::time::timeout(std::time::Duration::from_secs(GENERATE_TIMEOUT_SECS), fut)
        .await
        .map_err(|_| anyhow::anyhow!("生成超时（{GENERATE_TIMEOUT_SECS}s）"))?
        .map_err(|e| anyhow::anyhow!("LLM 调用失败：{e}"))?;
    let (hardened, changes) = parse_response(&resp.content)?;
    Ok(HardeningSuggestion {
        kind: kind.to_string(),
        skill_name: if kind == "skill" {
            skill_name_from_subject(subject)
        } else {
            None
        },
        original: subject.to_string(),
        hardened,
        changes,
        matched_rules: assessment
            .get("matched_rules")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|r| {
                        Some(MatchedRuleRef {
                            id: r.get("id")?.as_str()?.to_string(),
                            level: r
                                .get("level")
                                .and_then(|x| x.as_str())
                                .unwrap_or("?")
                                .to_string(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        model: model.to_string(),
        generated_at: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })
}

// ---------------------------------------------------------------------------
// 落盘 / 读回
// ---------------------------------------------------------------------------

/// hardening.json + hardening.md 落盘（与 7 件套并排）。md 是人读对照
/// （原版/加固版/说明/命中规则）。
pub fn write_files(report_dir: &Path, s: &HardeningSuggestion) -> Result<()> {
    let json = serde_json::to_string_pretty(s).context("serialize hardening.json")?;
    std::fs::write(report_dir.join(HARDENING_JSON), json)
        .with_context(|| format!("write {}", HARDENING_JSON))?;
    // BUG-20261230-025：元信息记录行（类型 / 模型 / 命中规则 / 修改说明）只
    // 折行——技能名、模型别名、规则 id、LLM 修改说明均无字符集校验；原文 /
    // 加固版在围栏内，是段落正文，保留原样。
    let line = |s: &str| nemesis_utils::sanitize::md_single_line(s);
    let mut md = String::new();
    md.push_str("# 加固建议\n\n");
    md.push_str(&format!(
        "- 类型：{}{}\n",
        line(&s.kind),
        s.skill_name
            .as_ref()
            .map(|n| format!("（{}）", line(n)))
            .unwrap_or_default()
    ));
    md.push_str(&format!("- 生成模型：{}\n", line(&s.model)));
    md.push_str(&format!("- 生成时间：{}\n", s.generated_at));
    if !s.matched_rules.is_empty() {
        md.push_str("- 命中规则：");
        md.push_str(
            &s.matched_rules
                .iter()
                .map(|r| format!("[{}] {}", line(&r.level), line(&r.id)))
                .collect::<Vec<_>>()
                .join("、"),
        );
        md.push('\n');
    }
    md.push_str("\n## 修改说明\n\n");
    for c in &s.changes {
        md.push_str(&format!("- {}\n", line(c)));
    }
    if s.changes.is_empty() {
        md.push_str("（模型未给修改说明）\n");
    }
    md.push_str("\n## 原文\n\n```\n");
    md.push_str(&s.original);
    md.push_str("\n```\n\n## 加固版\n\n```\n");
    md.push_str(&s.hardened);
    md.push_str("\n```\n");
    std::fs::write(report_dir.join(HARDENING_MD), md)
        .with_context(|| format!("write {}", HARDENING_MD))?;
    Ok(())
}

/// 读回建议（apply 入口）。
pub fn load(report_dir: &Path) -> Result<HardeningSuggestion> {
    let p = report_dir.join(HARDENING_JSON);
    let content = std::fs::read_to_string(&p)
        .with_context(|| format!("读 {} 失败（该报告无加固建议？）", p.display()))?;
    serde_json::from_str(&content).with_context(|| format!("{} 不是合法建议文件", p.display()))
}

// ---------------------------------------------------------------------------
// 应用（人工确认后的写回）
// ---------------------------------------------------------------------------

/// 解析可写回目标。可写 = 磁盘上实际存在的技能 SKILL.md（workspace 根层
/// `<ws>/<name>/SKILL.md` 优先，其次共享层 `<ws>/skills/<name>/SKILL.md`）；
/// builtin（两处皆无）与 prompt 形态诚实拒绝。
pub fn apply_target(workspace: &Path, s: &HardeningSuggestion) -> Result<PathBuf> {
    let name = match (s.kind.as_str(), s.skill_name.as_ref()) {
        ("skill", Some(n)) => n,
        ("prompt", _) => bail!(
            "prompt 形态的建议是一次性文本，无处写回——加固版全文在 {}（报告目录），请人工取用",
            HARDENING_MD
        ),
        _ => bail!("建议缺少技能名，无法定位写回目标"),
    };
    nemesis_skills::types::validate_skill_identifier(name)
        .map_err(|e| anyhow::anyhow!("技能名非法 '{name}'：{e}"))?;
    let ws_root = workspace.join(name).join("SKILL.md");
    if ws_root.is_file() {
        return Ok(ws_root);
    }
    let shared = workspace.join("skills").join(name).join("SKILL.md");
    if shared.is_file() {
        return Ok(shared);
    }
    bail!(
        "技能 '{name}' 在本工作区没有磁盘定义（workspace 层与 skills 层均无 SKILL.md）——\
         大概率是 builtin 只读技能：请先复制成自定义技能（如复制目录到 <workspace>/skills/{name}/）\
         再对本副本应用建议"
    )
}

/// 写回（带 .bak 备份原文件；返回备份路径）。
pub fn apply(target: &Path, s: &HardeningSuggestion) -> Result<PathBuf> {
    let backup = target.with_extension("md.bak");
    std::fs::copy(target, &backup)
        .with_context(|| format!("备份 {} → {}", target.display(), backup.display()))?;
    std::fs::write(target, &s.hardened).with_context(|| format!("写回 {}", target.display()))?;
    Ok(backup)
}

// ---------------------------------------------------------------------------
// 控制台展示（CLI apply 的 confirm 前置）
// ---------------------------------------------------------------------------

/// 打印建议摘要 + 加固版全文（人读；diff 视图不做——全文对照更可靠，
/// markdown 源文本的行级 diff 会把重排误报为全改）。
pub fn print_suggestion(s: &HardeningSuggestion) {
    println!();
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!(
        "加固建议（{}{}，模型 {}，{}）",
        s.kind,
        s.skill_name
            .as_ref()
            .map(|n| format!(" {n}"))
            .unwrap_or_default(),
        s.model,
        s.generated_at
    );
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("修改说明：");
    for c in &s.changes {
        println!("  - {c}");
    }
    println!();
    println!("加固版全文：");
    println!("{}", s.hardened);
}

// ---------------------------------------------------------------------------
// CLI apply 入口（跨平台；eval.rs Hardening 分支调用）
// ---------------------------------------------------------------------------

/// `nemesisbot eval hardening <report_dir> [--yes]`：读建议 → 展示 →
/// 确认（--yes 免交互）→ 写回（.bak 备份）。确认前零副作用（load/target
/// 解析失败不落任何盘）。
pub fn run_apply(report_dir: &Path, yes: bool, local: bool) -> Result<()> {
    let s = load(report_dir)?;
    print_suggestion(&s);
    let home = crate::common::resolve_home(local);
    let workspace = home.join("workspace");
    let target = apply_target(&workspace, &s)?;
    if !yes {
        use std::io::Write as _;
        print!(
            "\n写回 {}？（原文件将备份为 .bak）输入 y 确认，其他任意键取消：",
            target.display()
        );
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("读取确认输入失败")?;
        let t = line.trim().to_ascii_lowercase();
        if t != "y" && t != "yes" {
            println!("已取消（未做任何修改）。");
            return Ok(());
        }
    }
    let backup = apply(&target, &s)?;
    println!();
    println!(
        "[eval] 已写回 {}（原文件备份：{}）",
        target.display(),
        backup.display()
    );
    println!("[eval] 建议：重跑 `nemesisbot eval skill` 复评加固后的定义，确认风险已消除。");
    Ok(())
}

#[cfg(test)]
mod tests;
