// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 loop_tools.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

/// A tool that delivers a mid-turn message to the user's current session.
///
/// 2026-12-07 中途回复接线批：投递语义落地——工具本身只做 content 纯提取；
/// 投递由 loop 侧接线点完成（`execute_tool_batch` 内工具成功判定后按工具
/// 名识别：Work 时间线段 + jsonl 注记行 + 实时帧三连，仅面向人的会话）。
/// 旧 send_callback 机制（BUG-20261126-100 记录的零接线假声明）已整体拆除
/// ——回调签名不带 session_key 且需装配期接线，loop 侧按名识别是单一归宿。
pub struct MessageTool;

impl MessageTool {
    /// Create a new MessageTool.
    pub fn new() -> Self {
        Self
    }
}

impl Default for MessageTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for MessageTool {
    fn description(&self) -> String {
        // 投递语义描述（2026-12-07 接线批；BUG-20261126-100 的诚实化描述
        // 由本描述取代）。单一静态串——机器会话（worker/子代理）接线点
        // 整个跳过，调用为无害 no-op，不做场景注记。
        "Deliver a mid-turn message to the user's current session right \
         away (Dashboard work-timeline entry + IM message) instead of \
         waiting for your final reply. Use it for interim conclusions or \
         progress reports during long tasks. If you have no more work \
         after sending, just end your turn — an empty final reply is \
         automatically completed with your last mid-turn message."
            .to_string()
    }

    // vault：消息发送参与 mass_message 类别限额——群发风暴的
    // 量化刹车（配置缺省全关，声明本身零行为）。
    fn limit_categories(&self) -> &[&str] {
        &["mass_message"]
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "content": {
                    "type": "string",
                    "description": "The message content to deliver to the user"
                }
            },
            "required": ["content"]
        })
    }

    // set_context：无需 override——投递上下文（channel/chat_id/session_key）
    // 全部由 loop 侧接线点从 RequestContext 取用，工具本体零状态。

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        // Extract content from arguments（纯提取——返回值即工具结果回喂
        // 模型；投递三连在 loop 侧接线点，不在工具执行体内）。
        if let Some(c) = serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| {
                v.get("content")
                    .and_then(|c| c.as_str())
                    .map(str::to_string)
            })
        {
            return Ok(c);
        }
        Ok(args.to_string())
    }
}
