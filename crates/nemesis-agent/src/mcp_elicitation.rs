//! MCP elicitation → Dashboard 问题卡桥接（B68 经典实时面 + B63 任务
//! input_required 面的宿主实现）。
//!
//! nemesis-mcp 的 [`nemesis_mcp::client::ElicitationHandler`] 回调在这里落
//! 到 bot 的提问基建（`QuestionAsker` 共享槽）：`elicitation/create` 请求
//! 的 form schema 映射成表单/确认卡，用户作答映射回 `ElicitOutcome`。
//! 槽缺席（headless / exec_worker / ACP——工厂按 `has_question_surface`
//! 判定不装）= 恒 `Cancel`——诚实不卡：经典实时路径 server 收到 cancel
//! 自行降级；任务 input_required 无人应答时等待时钟不暂停，调用按预算/
//! 轮次照常收口（诚实边界：ACP 形态 elicitation 不可用）。
//!
//! 会话路由：卡的 `session_key`/`chat_id` 来自请求视图（client 入站分发
//! 器经 task-local 调用上下文取得——`mcp_bridge::McpToolBridge::execute`
//! 在每次工具调用外侧包裹）。

use nemesis_mcp::client::{ElicitOutcome, ElicitRequestView, ElicitationHandler};
use nemesis_types::agent::{QuestionField, QuestionOutcome, QuestionRequest};

/// 单卡字段数上限（与 question 工具同一单一真相源，超限截断 + 注记——
/// 工具侧是诚实拒绝，这里是服务端来的外部 schema，截断比拒绝可用）。
const MAX_FIELDS: usize = crate::loop_tools::QUESTION_MAX_FIELDS;

/// elicitation 卡默认等待窗口（秒；与 question 工具默认窗口同量级）。
/// 超时回 [`ElicitOutcome::Cancel`]（规范建议：超时诚实取消，不无限挂起
/// ——server 自行决定降级形态）。
pub(crate) const ELICIT_TIMEOUT_SECS: u64 = 120;

/// MCP elicitation → 问题卡桥（工厂装配；槽晚填——装配期持有
/// [`crate::loop_tools::QuestionBrokerSlot`]，`elicit` 时读槽取 broker，
/// 与 question 工具同一槽：gateway 在 loop 建成后注入
/// `WebQuestionBroker`，两者同享）。
pub struct QuestionCardElicitationHandler {
    slot: crate::loop_tools::QuestionBrokerSlot,
}

impl QuestionCardElicitationHandler {
    pub fn new(slot: crate::loop_tools::QuestionBrokerSlot) -> Self {
        Self { slot }
    }
}

/// form requestedSchema → 问题卡形态（纯函数，单测钉形态）：
/// - schema 无 `properties`（或非 object）→ 空字段列表 = 确认卡（选项
///   `同意`/`拒绝` 单选）；
/// - 有 properties → 字段列表：enum（字符串、2-6 项）→ `select`，其余
///   → `text`；顶层 `required` 数组成员 → 必填；
/// - 字段数超过 [`MAX_FIELDS`] 截断（问题文追加截断注记——不静默）；
/// - 问题正文带 `[MCP:<server>]` 前缀（卡面归属）。
pub(crate) fn plan_form(view: &ElicitRequestView) -> (String, Vec<QuestionField>) {
    let mut question = format!("[MCP:{}] {}", view.server, view.message);
    let schema = &view.requested_schema;
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
        return (question, Vec::new());
    };
    let required: std::collections::HashSet<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let mut fields = Vec::with_capacity(props.len().min(MAX_FIELDS));
    for (key, prop) in props {
        if fields.len() >= MAX_FIELDS {
            question.push_str(&format!("（schema 字段超过 {MAX_FIELDS} 个，其余截断）"));
            break;
        }
        let label = prop
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or(key)
            .to_string();
        let (field_type, options) = match select_options(prop) {
            Some(opts) => ("select".to_string(), opts),
            None => ("text".to_string(), Vec::new()),
        };
        fields.push(QuestionField {
            key: key.clone(),
            label,
            field_type,
            required: required.contains(key.as_str()),
            options,
        });
    }
    (question, fields)
}

/// 属性 schema 的枚举候选（`enum` 字符串数组、2-6 项）→ select 选项；
/// 其余（含 >6 项枚举——卡面 select 上限诚实回落 text）→ None。
fn select_options(prop: &serde_json::Value) -> Option<Vec<String>> {
    let enums = prop.get("enum")?.as_array()?;
    if enums.len() < 2 || enums.len() > 6 {
        return None;
    }
    enums
        .iter()
        .map(|v| v.as_str().map(|s| s.to_string()))
        .collect()
}

/// 表单作答 → `Accept` content（按属性声明类型做诚实转换：number/integer
/// 先 i64 后 f64 解析，boolean 认 true/false；都解不动/类型未知 = 字符串
/// 原样上送，server 侧 schema 校验失败自会回错——不猜）。
fn accept_form(
    schema: &serde_json::Value,
    values: std::collections::BTreeMap<String, String>,
) -> ElicitOutcome {
    let mut content = serde_json::Map::new();
    for (k, v) in values {
        let ty = schema
            .get("properties")
            .and_then(|p| p.get(&k))
            .and_then(|p| p.get("type"))
            .and_then(|t| t.as_str())
            .unwrap_or("string");
        let coerced = match ty {
            "number" | "integer" => v
                .trim()
                .parse::<i64>()
                .map(|n| serde_json::json!(n))
                .or_else(|_| v.trim().parse::<f64>().map(|n| serde_json::json!(n)))
                .unwrap_or_else(|_| serde_json::json!(v)),
            "boolean" => match v.trim() {
                "true" => serde_json::json!(true),
                "false" => serde_json::json!(false),
                _ => serde_json::json!(v),
            },
            _ => serde_json::json!(v),
        };
        content.insert(k, coerced);
    }
    ElicitOutcome::Accept(serde_json::Value::Object(content))
}

#[async_trait::async_trait]
impl ElicitationHandler for QuestionCardElicitationHandler {
    async fn elicit(&self, view: ElicitRequestView) -> ElicitOutcome {
        // 槽晚读：gateway 在 loop 建成后才注入 broker——装配期只拿得住槽。
        // 缺席（headless/exec_worker/ACP/测试直连）= 诚实 Cancel。
        let asker = match self.slot.read().clone() {
            Some(a) => a,
            None => return ElicitOutcome::Cancel,
        };
        let (question, fields) = plan_form(&view);
        // 空字段 = 确认卡（同意 → Accept({}) / 拒绝 → Decline）；表单卡
        // 走 broker 的 form 作答面（options/multi 不参与语义）。
        let (options, multi) = if fields.is_empty() {
            (vec!["同意".to_string(), "拒绝".to_string()], false)
        } else {
            (Vec::new(), false)
        };
        let request = QuestionRequest {
            question_id: crate::loop_tools::next_question_id(),
            question,
            options,
            multi,
            fields,
            chat_id: view.chat_id.clone().unwrap_or_default(),
            session_key: view.session_key.clone().unwrap_or_default(),
            timeout_secs: ELICIT_TIMEOUT_SECS,
            bypass_auto_approve: false,
        };
        // broker 同步阻塞语义：question 工具同款 spawn_blocking（让出
        // tokio worker；窗口内作答/超时都有结局）。
        let outcome = tokio::task::spawn_blocking(move || asker.ask(request)).await;
        match outcome {
            Ok(Ok(QuestionOutcome::AnsweredForm(values))) => {
                accept_form(&view.requested_schema, values)
            }
            // 确认卡作答（单选恰一项）。
            Ok(Ok(QuestionOutcome::Answered(sel))) => {
                if sel.iter().any(|s| s == "同意") {
                    ElicitOutcome::Accept(serde_json::json!({}))
                } else {
                    ElicitOutcome::Decline
                }
            }
            // 超时 / 急停强制了结 / broker 内部故障 / join 失败——一律
            // Cancel（诚实取消，不猜用户意志）。
            _ => ElicitOutcome::Cancel,
        }
    }
}

#[cfg(test)]
mod tests;
