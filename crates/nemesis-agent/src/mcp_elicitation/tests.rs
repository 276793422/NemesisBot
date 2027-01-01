use super::*;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

/// 捕获请求 + 按脚本回结局的 QuestionAsker 桩。
struct StubAsker {
    seen: StdMutex<Vec<QuestionRequest>>,
    script: Box<dyn Fn(&QuestionRequest) -> QuestionOutcome + Send + Sync>,
}

impl StubAsker {
    fn answering(
        script: impl Fn(&QuestionRequest) -> QuestionOutcome + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            seen: StdMutex::new(Vec::new()),
            script: Box::new(script),
        })
    }
}

impl nemesis_types::agent::QuestionAsker for StubAsker {
    fn ask(&self, request: QuestionRequest) -> Result<QuestionOutcome, String> {
        let outcome = (self.script)(&request);
        self.seen.lock().unwrap().push(request);
        Ok(outcome)
    }
}

fn view(schema: serde_json::Value) -> ElicitRequestView {
    ElicitRequestView {
        message: "请补充信息".to_string(),
        requested_schema: schema,
        server: "tools-srv".to_string(),
        session_key: Some("agent:main:session:s1".to_string()),
        chat_id: Some("chat-9".to_string()),
    }
}

fn slot_with(
    asker: Arc<dyn nemesis_types::agent::QuestionAsker>,
) -> crate::loop_tools::QuestionBrokerSlot {
    Arc::new(parking_lot::RwLock::new(Some(asker)))
}

// ---------------------------------------------------------------------------
// plan_form
// ---------------------------------------------------------------------------

#[test]
fn plan_form_no_properties_is_confirm_card() {
    let (q, fields) = plan_form(&view(serde_json::json!({"type": "object"})));
    assert!(fields.is_empty(), "无 properties = 确认卡（空字段）");
    assert!(q.starts_with("[MCP:tools-srv] "), "卡面归属前缀: {q}");
    assert!(q.contains("请补充信息"));
}

#[test]
fn plan_form_maps_select_text_and_required() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "level": {"type": "string", "title": "级别", "enum": ["low", "mid", "high"]},
            "name": {"type": "string", "title": "名称"},
            "count": {"type": "integer", "title": "数量"},
            "flag": {"type": "boolean"},
            "many": {"type": "string", "enum": ["a", "b", "c", "d", "e", "f", "g"]},
            "solo": {"type": "string", "enum": ["only"]}
        },
        "required": ["name"]
    });
    let (_q, fields) = plan_form(&view(schema));
    assert_eq!(fields.len(), 6);
    let level = fields.iter().find(|f| f.key == "level").unwrap();
    assert_eq!(level.field_type, "select");
    assert_eq!(level.label, "级别");
    assert_eq!(level.options, vec!["low", "mid", "high"]);
    assert!(!level.required);
    let name = fields.iter().find(|f| f.key == "name").unwrap();
    assert!(name.required, "required 数组成员 = 必填");
    assert_eq!(name.field_type, "text");
    let count = fields.iter().find(|f| f.key == "count").unwrap();
    assert_eq!(count.field_type, "text", "非枚举数值/布尔 → text");
    let many = fields.iter().find(|f| f.key == "many").unwrap();
    assert_eq!(many.field_type, "text", ">6 项枚举诚实回落 text");
    let solo = fields.iter().find(|f| f.key == "solo").unwrap();
    assert_eq!(solo.field_type, "text", "单项枚举不成 select");
}

#[test]
fn plan_form_caps_fields_with_visible_note() {
    let mut props = serde_json::Map::new();
    for i in 0..10 {
        props.insert(format!("f{i}"), serde_json::json!({"type": "string"}));
    }
    let schema = serde_json::json!({"type": "object", "properties": props});
    let (q, fields) = plan_form(&view(schema));
    assert_eq!(fields.len(), MAX_FIELDS, "超限截断到上限");
    assert!(q.contains("截断"), "截断必须有可见注记: {q}");
}

#[test]
fn accept_form_coerces_by_declared_types() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "n": {"type": "integer"},
            "x": {"type": "number"},
            "b": {"type": "boolean"},
            "s": {"type": "string"}
        }
    });
    let values: std::collections::BTreeMap<String, String> = [
        ("n".to_string(), "42".to_string()),
        ("x".to_string(), " 1.5 ".to_string()),
        ("b".to_string(), "true".to_string()),
        ("s".to_string(), "hello".to_string()),
    ]
    .into_iter()
    .collect();
    let ElicitOutcome::Accept(content) = accept_form(&schema, values) else {
        panic!("expected Accept");
    };
    assert_eq!(content["n"], serde_json::json!(42));
    assert_eq!(content["x"], serde_json::json!(1.5));
    assert_eq!(content["b"], serde_json::json!(true));
    assert_eq!(content["s"], serde_json::json!("hello"));
}

#[test]
fn accept_form_untidy_values_fall_back_to_strings() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"n": {"type": "integer"}, "b": {"type": "boolean"}}
    });
    let values: std::collections::BTreeMap<String, String> = [
        ("n".to_string(), "abc".to_string()),
        ("b".to_string(), "maybe".to_string()),
    ]
    .into_iter()
    .collect();
    let ElicitOutcome::Accept(content) = accept_form(&schema, values) else {
        panic!("expected Accept");
    };
    assert_eq!(
        content["n"],
        serde_json::json!("abc"),
        "解不动 = 字符串原样"
    );
    assert_eq!(content["b"], serde_json::json!("maybe"));
}

// ---------------------------------------------------------------------------
// handler 桥接
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handler_without_broker_cancels() {
    let slot: crate::loop_tools::QuestionBrokerSlot = Arc::new(parking_lot::RwLock::new(None));
    let h = QuestionCardElicitationHandler::new(slot);
    let out = h.elicit(view(serde_json::json!({}))).await;
    assert!(matches!(out, ElicitOutcome::Cancel), "槽缺席 = 诚实 Cancel");
}

#[tokio::test]
async fn confirm_card_agree_maps_to_accept_decline_to_decline() {
    for (picked, want_decline) in [("同意", false), ("拒绝", true)] {
        let stub = StubAsker::answering(move |req: &QuestionRequest| {
            assert!(req.fields.is_empty(), "确认卡不带表单字段");
            assert_eq!(req.options, vec!["同意", "拒绝"]);
            assert!(!req.multi);
            assert_eq!(req.timeout_secs, ELICIT_TIMEOUT_SECS);
            assert_eq!(req.session_key, "agent:main:session:s1");
            assert_eq!(req.chat_id, "chat-9");
            QuestionOutcome::Answered(vec![picked.to_string()])
        });
        let h = QuestionCardElicitationHandler::new(slot_with(stub));
        let out = h.elicit(view(serde_json::json!({}))).await;
        if want_decline {
            assert!(matches!(out, ElicitOutcome::Decline), "拒绝 → Decline");
        } else {
            assert!(
                matches!(&out, ElicitOutcome::Accept(v) if v == &serde_json::json!({})),
                "同意 → Accept({{}})"
            );
        }
    }
}

#[tokio::test]
async fn form_card_answer_is_coerced_into_accept() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"count": {"type": "integer"}}
    });
    let stub = StubAsker::answering(|req: &QuestionRequest| {
        assert_eq!(req.fields.len(), 1);
        assert_eq!(req.fields[0].key, "count");
        QuestionOutcome::AnsweredForm(
            [("count".to_string(), "7".to_string())]
                .into_iter()
                .collect(),
        )
    });
    let h = QuestionCardElicitationHandler::new(slot_with(stub));
    let out = h.elicit(view(schema)).await;
    assert!(
        matches!(&out, ElicitOutcome::Accept(v) if v == &serde_json::json!({"count": 7})),
        "表单作答按声明类型转换: {out:?}"
    );
}

#[tokio::test]
async fn timeout_and_broker_error_map_to_cancel() {
    // 超时。
    let stub = StubAsker::answering(|_| QuestionOutcome::Timeout);
    let h = QuestionCardElicitationHandler::new(slot_with(stub));
    assert!(matches!(
        h.elicit(view(serde_json::json!({}))).await,
        ElicitOutcome::Cancel
    ));
    // broker 内部故障。
    struct BrokenAsker;
    impl nemesis_types::agent::QuestionAsker for BrokenAsker {
        fn ask(&self, _request: QuestionRequest) -> Result<QuestionOutcome, String> {
            Err("broker poisoned".to_string())
        }
    }
    let h = QuestionCardElicitationHandler::new(slot_with(Arc::new(BrokenAsker)));
    assert!(matches!(
        h.elicit(view(serde_json::json!({}))).await,
        ElicitOutcome::Cancel
    ));
}
