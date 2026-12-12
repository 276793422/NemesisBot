//! `call::unwrap_result_val` 回归锁（BUG-20261213-027）。

use wasmtime::component::Val;

use crate::call::unwrap_result_val;

/// BUG-20261213-027：host-error 变体携带 `Val::String` 载荷时，JSON 中的
/// `err.detail` 必须是原字符串本身（不得经 `Value::String::to_string()` 二次
/// JSON 转义多包一层双引号，与宿主 `bindings.rs` 契约一致）。
#[test]
fn host_error_string_detail_is_not_double_quoted() {
    let val = Val::Result(Err(Some(Box::new(Val::Variant(
        "policy-denied".into(),
        Some(Box::new(Val::String(
            "domain \"evil.example\" blocked".into(),
        ))),
    )))));
    let json_str = unwrap_result_val(&val).expect("err variant serializes cleanly");
    let v: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
    assert_eq!(v["err"]["tag"], "policy-denied");
    assert_eq!(
        v["err"]["detail"], "domain \"evil.example\" blocked",
        "detail 不得多包双引号或二次转义，实得: {json_str}"
    );
}

#[test]
fn host_error_unit_variant_and_ok_payload_preserve_contract() {
    let no_perm = Val::Result(Err(Some(Box::new(Val::Variant(
        "no-permission".into(),
        None,
    )))));
    let v: serde_json::Value = serde_json::from_str(&unwrap_result_val(&no_perm).unwrap()).unwrap();
    assert_eq!(v["err"]["tag"], "no-permission");
    assert_eq!(v["err"]["detail"], "");

    let ok_val = Val::Result(Ok(Some(Box::new(Val::String("hello".into())))));
    let v2: serde_json::Value = serde_json::from_str(&unwrap_result_val(&ok_val).unwrap()).unwrap();
    assert_eq!(v2["ok"], "hello");
}
