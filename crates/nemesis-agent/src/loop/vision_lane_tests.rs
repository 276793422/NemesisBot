//! （vision 闸 lane 感知）文案分叉测试：判否注记与图片工具前置拒绝按
//! 判定来源分叉——模型级判否说模型（历史文案**逐字节不变**，replay
//! 字节一致回归锁），通道级判否（Lane，CLI 型接入 wire 载不了图）说
//! 通道。单一出口 = `vision_projection_notes`（turn 级 / message 级
//! 两投影共用），拒绝文案在 `vision_gated_image_tool_refusal` 内分叉。

fn lane_source() -> nemesis_types::capability::VisionSource {
    nemesis_types::capability::VisionSource::Lane
}

fn model_source() -> nemesis_types::capability::VisionSource {
    nemesis_types::capability::VisionSource::User
}

/// 单一出口分叉：Lane 形态点名通道，模型级形态逐字节等于历史文案。
#[test]
fn vision_projection_notes_branch_by_source() {
    let (cur_lane, hist_lane) = crate::r#loop::messages::vision_projection_notes(lane_source());
    assert_eq!(cur_lane, "[图片未发送: 当前通道不支持图像传输，图片已忽略]");
    assert_eq!(hist_lane, "[图片已省略: 当前通道仅支持文本]");

    let (cur_model, hist_model) = crate::r#loop::messages::vision_projection_notes(model_source());
    // 模型级文案逐字节回归锁（老记录重放 / 存量会话字节一致的前提）。
    assert_eq!(
        cur_model,
        "[图片未发送: 当前模型 vision=no（不支持图像输入），图片已忽略]"
    );
    assert_eq!(hist_model, "[图片已省略: 当前模型仅支持文本]");

    // 非 Lane 的模型级来源（Probe/Name/DefaultAllow）与 User 同文案。
    for s in [
        nemesis_types::capability::VisionSource::Probe,
        nemesis_types::capability::VisionSource::Name,
        nemesis_types::capability::VisionSource::DefaultAllow,
    ] {
        assert_eq!(
            crate::r#loop::messages::vision_projection_notes(s),
            (cur_model, hist_model),
            "{s:?} 必须落模型级文案"
        );
    }
}

/// turn 级投影 lane 形态：当前轮/历史轮注记点名通道；同输入同输出。
#[test]
fn project_turns_lane_form_notes() {
    let mk = |role: &str, content: &str| crate::types::ConversationTurn {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: chrono::Local::now().to_rfc3339(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    };
    let mut hist = mk("user", "第一张");
    hist.image_refs = vec!["a.png".into()];
    let mut cur = mk("user", "第二张");
    cur.image_refs = vec!["b.png".into()];
    let mut turns = vec![mk("system", "sys"), hist, mk("assistant", "好的"), cur];

    crate::r#loop::messages::project_turns_for_no_vision(&mut turns, Some(3), lane_source());
    assert_eq!(
        turns[1].content, "第一张\n[图片已省略: 当前通道仅支持文本]",
        "历史轮 lane 文案"
    );
    assert_eq!(
        turns[3].content, "第二张\n[图片未发送: 当前通道不支持图像传输，图片已忽略]",
        "当前轮 lane 文案"
    );
    assert!(turns.iter().all(|t| t.image_refs.is_empty()));
}

/// 图片工具前置拒绝分叉：模型级文案逐字节不变；Lane 文案点名通道；
/// 放行 / 非图片工具恒 None。
#[test]
fn vision_gated_refusal_branch_by_source() {
    use crate::r#loop::tool_dispatch::vision_gated_image_tool_refusal;
    use nemesis_types::capability::{VisionResolution, VisionSource};
    let denied = |supported, source| {
        vision_gated_image_tool_refusal(VisionResolution { supported, source }, "read_image")
    };

    // 模型级判否：逐字节历史文案（回归锁）。
    assert_eq!(
        denied(false, VisionSource::User).unwrap(),
        "Error: tool 'read_image' produces image output, but the current model does not support \
vision input (vision=no) — the image would never reach any model. Refused without side effects. \
If you need image content, ask the user to switch to a vision-capable model, or work from the \
text-only information available. Do NOT retry this tool."
    );
    // 通道级判否：lane 文案。
    let lane = denied(false, VisionSource::Lane).unwrap();
    assert!(
        lane.contains("current transport channel cannot carry images"),
        "lane 拒绝文案必须点名通道，got: {lane}"
    );
    assert!(
        !lane.contains("vision=no"),
        "lane 拒绝文案不得说模型 vision=no，got: {lane}"
    );
    // 放行（无论来源）恒 None；判否但非图片工具恒 None。
    assert!(denied(true, VisionSource::Lane).is_none());
    assert!(denied(true, VisionSource::User).is_none());
    assert!(
        vision_gated_image_tool_refusal(
            VisionResolution {
                supported: false,
                source: VisionSource::Lane,
            },
            "exec"
        )
        .is_none(),
        "非图片工具不进 vision 前置闸"
    );
}
