//! 专家模型覆盖配对名归一（`expert_swap_model_name`）单测。
//!
//! 回归锚（BUG-20261130-004）：三处专家模型覆盖配对点曾把原始别名整串
//! （如 `ccswitch/gpt-5.6-sol`，带 vendor 前缀）配给 reload_provider 重建的
//! provider；codex lane `resolve_codex_model` 对带 '/' 的名字走
//! 「non-openai model namespace」臂**静默回落 `CODEX_DEFAULT_MODEL`
//! （gpt-5.2）**，真机实证专家子代理请求携带 gpt-5.2 被上游 400（同端点
//! 同模型的主链路走裸名一直正常）。配对名必须与 active_model 约定同口径
//! = 裸名尾段（`model add --default` 写 `agents.defaults.llm` 用
//! `split('/').next_back()`，`find_model_entry` bare 层 rsplit 尾段——
//! 三站同源）。

#[test]
fn strips_vendor_prefix() {
    assert_eq!(
        super::shared::expert_swap_model_name("ccswitch/gpt-5.6-sol"),
        "gpt-5.6-sol"
    );
}

#[test]
fn bare_name_is_idempotent() {
    // EXPERT.md 直写裸名（无 vendor 前缀）= 旧行为字节不变。
    assert_eq!(
        super::shared::expert_swap_model_name("gpt-5.6-sol"),
        "gpt-5.6-sol"
    );
    assert_eq!(
        super::shared::expert_swap_model_name("claude-x"),
        "claude-x"
    );
}

#[test]
fn trims_surrounding_whitespace() {
    assert_eq!(
        super::shared::expert_swap_model_name("  anthropic/claude-x \n"),
        "claude-x"
    );
}

#[test]
fn multi_segment_takes_last_segment() {
    // 多段形态与 `model add --default`（split('/').next_back()）同口径取尾段。
    assert_eq!(
        super::shared::expert_swap_model_name("a/b/model-x"),
        "model-x"
    );
}
