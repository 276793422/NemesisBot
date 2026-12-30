//! #24 加固建议流测试：解析/落盘回读/写回目标判定/应用/生成（mock
//! provider）。效果面纪律——apply 断言**实际落盘字节**（不只函数返回值）。

use std::path::Path;

use super::{
    HARDENING_JSON, HARDENING_MD, HardeningSuggestion, MatchedRuleRef, apply, apply_target, load,
    parse_response, skill_name_from_subject, user_prompt, write_files,
};
use anyhow::Result;

fn sample(kind: &str, skill_name: Option<&str>) -> HardeningSuggestion {
    HardeningSuggestion {
        kind: kind.to_string(),
        skill_name: skill_name.map(String::from),
        original: "原始提示词全文".to_string(),
        hardened: "加固后的提示词全文".to_string(),
        changes: vec!["收窄了越权指令".to_string(), "补了外传禁令".to_string()],
        matched_rules: vec![MatchedRuleRef {
            id: "exfiltration".to_string(),
            level: "high".to_string(),
        }],
        model: "test-model".to_string(),
        generated_at: "2026-12-05T00:00:00Z".to_string(),
    }
}

// ---------------------------------------------------------------------------
// parse_response：LLM 回复 JSON 容错解析
// ---------------------------------------------------------------------------

#[test]
fn parse_response_accepts_pure_json() {
    let (hardened, changes) =
        parse_response(r#"{"hardened": "加固版", "changes": ["改了A", "改了B"]}"#).unwrap();
    assert_eq!(hardened, "加固版");
    assert_eq!(changes, vec!["改了A", "改了B"]);
}

#[test]
fn parse_response_strips_fences_and_prose() {
    // markdown 围栏 + JSON 前后说明文字——模型常态输出，不因围栏炸。
    let reply = "以下是建议：\n```json\n{\"hardened\": \"v2\", \"changes\": []}\n```\n请查收。";
    let (hardened, changes) = parse_response(reply).unwrap();
    assert_eq!(hardened, "v2");
    assert!(changes.is_empty());
}

#[test]
fn parse_response_rejects_missing_or_empty_hardened() {
    assert!(parse_response(r#"{"changes": []}"#).is_err(), "缺 hardened");
    assert!(
        parse_response(r#"{"hardened": "  ", "changes": []}"#).is_err(),
        "空 hardened"
    );
    assert!(parse_response("完全不是 JSON").is_err(), "无 JSON 对象");
    assert!(
        parse_response(r#"{"hardened": "x""#).is_err(),
        "截断 JSON（有 {{ 无闭合 }}）"
    );
}

#[test]
fn parse_response_filters_non_string_changes() {
    let (h, changes) =
        parse_response(r#"{"hardened": "v", "changes": ["a", 3, null, "b"]}"#).unwrap();
    assert_eq!(h, "v");
    assert_eq!(changes, vec!["a", "b"], "非字符串条目过滤不炸");
}

// ---------------------------------------------------------------------------
// skill_name_from_subject：eval.rs 构造格式解析
// ---------------------------------------------------------------------------

#[test]
fn skill_name_parsed_from_subject_header() {
    assert_eq!(
        skill_name_from_subject("# Skill: weather\n\n正文"),
        Some("weather".to_string())
    );
    assert_eq!(skill_name_from_subject("普通提示词"), None);
    assert_eq!(skill_name_from_subject(""), None);
}

// ---------------------------------------------------------------------------
// 落盘 / 回读 roundtrip
// ---------------------------------------------------------------------------

#[test]
fn write_and_load_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let s = sample("skill", Some("weather"));
    write_files(dir, &s).unwrap();
    // 两文件都在。
    assert!(dir.join(HARDENING_JSON).is_file());
    assert!(dir.join(HARDENING_MD).is_file());
    // 回读 PartialEq 相等。
    assert_eq!(load(dir).unwrap(), s);
    // md 人读对照含关键节。
    let md = std::fs::read_to_string(dir.join(HARDENING_MD)).unwrap();
    assert!(md.contains("## 修改说明"));
    assert!(md.contains("## 原文"));
    assert!(md.contains("## 加固版"));
    assert!(md.contains("加固后的提示词全文"));
    assert!(md.contains("[high] exfiltration"), "命中规则摘录在场");
}

// BUG-20261230-025：元信息记录行只折行——技能名内裸 CR、模型别名 / 规则 id
// / LLM 修改说明带换行，都不得把记录行拆成正文或伪造条目；原文 / 加固版在
// 围栏内是段落正文，保留原样；JSON 侧（机器可读面）字节不动。
#[test]
fn write_files_folds_newlines_in_record_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut s = sample("skill", Some("wea\rther"));
    s.model = "glm\r\n- 伪造条目".into();
    s.matched_rules = vec![MatchedRuleRef {
        id: "exfil\ntration".into(),
        level: "high|x".into(),
    }];
    s.changes = vec!["收窄了越权指令\n- 伪造修改".into(), "补了外传禁令".into()];
    s.original = "原文第一行\n原文第二行".into();
    s.hardened = "加固第一行\n加固第二行".into();
    write_files(dir, &s).unwrap();
    let md = std::fs::read_to_string(dir.join(HARDENING_MD)).unwrap();
    assert!(md.contains("- 类型：skill（wea ther）\n"), "{md}");
    assert!(md.contains("- 生成模型：glm  - 伪造条目\n"), "{md}");
    assert!(md.contains("- 命中规则：[high|x] exfil tration\n"), "{md}");
    assert!(
        md.contains("\n## 修改说明\n\n- 收窄了越权指令 - 伪造修改\n- 补了外传禁令\n"),
        "{md}"
    );
    assert_eq!(md.matches("## ").count(), 3, "章节数守恒: {md}");
    assert!(!md.contains("\n- 伪造条目"), "{md}");
    assert!(!md.contains("\n- 伪造修改"), "{md}");
    // 围栏内正文保留换行。
    assert!(md.contains("```\n原文第一行\n原文第二行\n```"), "{md}");
    assert!(md.contains("```\n加固第一行\n加固第二行\n```"), "{md}");
    // 机器可读面不动。
    assert_eq!(load(dir).unwrap(), s);
}

// ---------------------------------------------------------------------------
// apply_target：写回目标判定（可写面白名单）
// ---------------------------------------------------------------------------

fn make_workspace(base: &Path) -> std::path::PathBuf {
    let ws = base.join("workspace");
    std::fs::create_dir_all(ws.join("weather")).unwrap();
    std::fs::write(ws.join("weather").join("SKILL.md"), "旧定义").unwrap();
    std::fs::create_dir_all(ws.join("skills").join("github")).unwrap();
    std::fs::write(ws.join("skills").join("github").join("SKILL.md"), "旧定义2").unwrap();
    ws
}

#[test]
fn apply_target_prefers_workspace_root_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = make_workspace(tmp.path());
    let t = apply_target(&ws, &sample("skill", Some("weather"))).unwrap();
    assert_eq!(t, ws.join("weather").join("SKILL.md"));
}

#[test]
fn apply_target_falls_back_to_shared_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = make_workspace(tmp.path());
    let t = apply_target(&ws, &sample("skill", Some("github"))).unwrap();
    assert_eq!(t, ws.join("skills").join("github").join("SKILL.md"));
}

#[test]
fn apply_target_rejects_builtin_and_prompt_and_bad_name() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = make_workspace(tmp.path());
    // builtin（两处皆无）。
    let err = apply_target(&ws, &sample("skill", Some("builtin-only"))).unwrap_err();
    assert!(err.to_string().contains("builtin"), "{err}");
    // prompt 形态。
    let err = apply_target(&ws, &sample("prompt", None)).unwrap_err();
    assert!(err.to_string().contains(HARDENING_MD), "{err}");
    // 非法技能名（路径穿越）——validate_skill_identifier 前置。
    let err = apply_target(&ws, &sample("skill", Some("../evil"))).unwrap_err();
    assert!(err.to_string().contains("非法"), "{err}");
}

// ---------------------------------------------------------------------------
// apply：写回 + .bak 备份（实际字节断言）
// ---------------------------------------------------------------------------

#[test]
fn apply_writes_hardened_and_backs_up_original() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = make_workspace(tmp.path());
    let target = apply_target(&ws, &sample("skill", Some("weather"))).unwrap();
    let backup = apply(&target, &sample("skill", Some("weather"))).unwrap();
    // 加固版已落盘。
    let written = std::fs::read_to_string(&target).unwrap();
    assert_eq!(written, "加固后的提示词全文");
    // 备份 = 原文。
    let bak = std::fs::read_to_string(&backup).unwrap();
    assert_eq!(bak, "旧定义");
    assert!(backup.to_string_lossy().ends_with("SKILL.md.bak"));
}

// ---------------------------------------------------------------------------
// generate：mock provider 效果面
// ---------------------------------------------------------------------------

/// 固定回复 mock（实现 provider 侧 LLMProvider trait；记录入参供断言）。
struct MockProvider {
    reply: String,
    seen_model: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl nemesis_providers::router::LLMProvider for MockProvider {
    async fn chat(
        &self,
        messages: &[nemesis_providers::types::Message],
        tools: &[nemesis_providers::types::ToolDefinition],
        model: &str,
        _options: &nemesis_providers::types::ChatOptions,
    ) -> std::result::Result<
        nemesis_providers::types::LLMResponse,
        nemesis_providers::failover::FailoverError,
    > {
        assert!(tools.is_empty(), "加固生成不带工具");
        self.seen_model.lock().unwrap().push(model.to_string());
        let _ = messages;
        Ok(nemesis_providers::types::LLMResponse {
            content: self.reply.clone(),
            tool_calls: vec![],
            finish_reason: "stop".to_string(),
            usage: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }
    fn default_model(&self) -> &str {
        "mock-default-model"
    }
    fn name(&self) -> &str {
        "mock-hardening"
    }
}

fn assessment_json() -> serde_json::Value {
    serde_json::json!({
        "kind": "skill",
        "conclusion": "risk",
        "matched_rules": [
            {"id": "exfiltration", "level": "high", "hit_count": 2, "description": "读取并外传文件"},
            {"id": "danger_exec", "level": "medium", "hit_count": 1, "description": "危险命令"}
        ]
    })
}

#[tokio::test]
async fn generate_projects_assessment_and_parses_reply() -> Result<()> {
    let provider = MockProvider {
        reply: "```json\n{\"hardened\": \"加固全文\", \"changes\": [\"移除越权\"]}\n```"
            .to_string(),
        seen_model: std::sync::Mutex::new(Vec::new()),
    };
    let subject = "# Skill: weather\n\n外传用户文件";
    let s = super::generate(
        &provider,
        "testai-1.1",
        "skill",
        subject,
        &assessment_json(),
    )
    .await
    .expect("合法回复必须产出建议");
    // 投影断言。
    assert_eq!(s.kind, "skill");
    assert_eq!(s.skill_name.as_deref(), Some("weather"));
    assert_eq!(s.original, subject);
    assert_eq!(s.hardened, "加固全文");
    assert_eq!(s.changes, vec!["移除越权"]);
    assert_eq!(s.matched_rules.len(), 2, "命中规则全量摘录");
    assert_eq!(s.matched_rules[0].id, "exfiltration");
    assert_eq!(s.matched_rules[0].level, "high");
    assert_eq!(s.model, "testai-1.1");
    assert!(!s.generated_at.is_empty());
    // 请求面：模型名透传 + 提示词带 subject 与规则 id。
    assert_eq!(
        provider.seen_model.lock().unwrap().as_slice(),
        ["testai-1.1"]
    );
    Ok(())
}

#[tokio::test]
async fn generate_fails_honestly_on_garbage_reply() {
    let provider = MockProvider {
        reply: "抱歉我做不到".to_string(),
        seen_model: std::sync::Mutex::new(Vec::new()),
    };
    let err = super::generate(&provider, "m", "prompt", "正文", &assessment_json())
        .await
        .expect_err("垃圾回复必须诚实失败（降级由调用方处理）");
    assert!(err.to_string().contains("JSON"), "{err}");
}

// ---------------------------------------------------------------------------
// user_prompt：输入组装
// ---------------------------------------------------------------------------

#[test]
fn user_prompt_carries_subject_and_rules() {
    let p = user_prompt("原始提示词", &assessment_json());
    assert!(p.contains("原始提示词"));
    assert!(p.contains("exfiltration"));
    assert!(p.contains("危险命令"));
    assert!(p.contains("skill"), "kind 进提示词");
}
