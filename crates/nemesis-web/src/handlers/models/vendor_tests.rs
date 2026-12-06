//! 供应商合规档案三键（国标批 4 2026-12-06）WSAPI 面：models.add 三可选
//! 键落盘（非空 trim / 缺省零噪音）+ models.update_field 三 case（set /
//! 空串 Null 哨兵移键 / 兄弟 extra 存活）。compliance 门控测试（models.rs
//! `#[cfg(all(test, feature = "compliance"))]` 声明）——裁剪态整文件退出
//! 编译（裁剪态写入路径 loud 拒绝，由 add/update_field 的 cfg 分支承担，
//! 此处不重复钉）。

use super::*;

fn home_str(dir: &tempfile::TempDir) -> String {
    dir.path().to_string_lossy().to_string()
}

/// 单条目 seed（vendor 测试自足——tests.rs 的 SEED 是其模块私有常量）。
const SEED: &str = r#"{
  "model_list": [
    {
      "model_name": "m1",
      "model": "qwen/qwen3-30b",
      "api_key": "sk-secret",
      "custom_note": "keep-me"
    }
  ]
}"#;

fn write_config(home: &std::path::Path, body: &str) {
    std::fs::write(home.join("config.json"), body).unwrap();
}

fn read_config_raw(home: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn add_persists_vendor_keys_and_omits_when_absent() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // base_url 钉死本机死端口：密闭（add 写盘后跑保存时轻校验）。
    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "v1", "model": "qwen/qwen3-30b", "key": "sk-1",
            "base_url": "http://127.0.0.1:1",
            "vendor_filing": "  京网信备 2026-001 号  ",
            "vendor_agreement": "已签协议 v2",
            "vendor_data_source": "供应商自有语料"
        }),
    )
    .await
    .unwrap()
    .unwrap();

    let cfg = read_config_raw(dir.path());
    let list = cfg["model_list"].as_array().unwrap();
    let v1 = list.iter().find(|m| m["model_name"] == "v1").unwrap();
    assert_eq!(v1["vendor_filing"], "京网信备 2026-001 号", "trim 后落盘");
    assert_eq!(v1["vendor_agreement"], "已签协议 v2");
    assert_eq!(v1["vendor_data_source"], "供应商自有语料");

    // 缺省 add：三键缺席（条目零噪音——键缺席 = 未备案语义）。
    h.add(
        &home_str(&dir),
        &serde_json::json!({ "name": "v2", "model": "test/testai-1.1", "key": "k",
            "base_url": "http://127.0.0.1:1" }),
    )
    .await
    .unwrap()
    .unwrap();
    let cfg = read_config_raw(dir.path());
    let list = cfg["model_list"].as_array().unwrap();
    let v2 = list.iter().find(|m| m["model_name"] == "v2").unwrap();
    assert!(v2.get("vendor_filing").is_none(), "缺省不写键");
    assert!(v2.get("vendor_agreement").is_none());
    assert!(v2.get("vendor_data_source").is_none());
}

#[tokio::test]
async fn add_whitespace_only_vendor_values_omitted() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "w1", "model": "test/testai-1.1", "key": "k",
            "base_url": "http://127.0.0.1:1",
            "vendor_filing": "   ",
            "vendor_agreement": "\t\n"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let cfg = read_config_raw(dir.path());
    let list = cfg["model_list"].as_array().unwrap();
    let w1 = list.iter().find(|m| m["model_name"] == "w1").unwrap();
    assert!(w1.get("vendor_filing").is_none(), "空白 trim 后空 = 不写键");
    assert!(w1.get("vendor_agreement").is_none());
}

#[test]
fn update_field_vendor_set_and_clear() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // set：trim 落盘。
    let out = h
        .update_field(
            &home_str(&dir),
            &serde_json::json!({ "name": "m1", "field": "vendor_filing", "value": " 沪备-77 " }),
            &super::tests::make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
    assert_eq!(out["updated"], true);
    assert_eq!(out["value"], "沪备-77");
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["vendor_filing"],
        "沪备-77"
    );

    // clear：空串 = Null 哨兵移键（字节不留 `"key": null` 垃圾）。
    let out = h
        .update_field(
            &home_str(&dir),
            &serde_json::json!({ "name": "m1", "field": "vendor_filing", "value": "  " }),
            &super::tests::make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
    assert_eq!(out["updated"], true);
    assert!(out["value"].is_null(), "清除回投影 null");
    let m1 = &read_config_raw(dir.path())["model_list"][0];
    assert!(
        m1.get("vendor_filing").is_none(),
        "空串清除 = 移键（非 Null 值残留）"
    );
    // 兄弟 extra 存活（raw RMW 语义）。
    assert_eq!(m1["custom_note"], "keep-me");
}

#[test]
fn update_field_vendor_rejects_non_string() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let err = h
        .update_field(
            &home_str(&dir),
            &serde_json::json!({ "name": "m1", "field": "vendor_data_source", "value": 42 }),
            &super::tests::make_ctx(&dir),
        )
        .unwrap_err();
    assert!(
        err.contains("must be a string"),
        "非字符串 loud 拒绝: {err}"
    );
}

#[test]
fn update_field_vendor_in_supported_list_on_unknown_error() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let err = h
        .update_field(
            &home_str(&dir),
            &serde_json::json!({ "name": "m1", "field": "vendor_nothing", "value": "x" }),
            &super::tests::make_ctx(&dir),
        )
        .unwrap_err();
    assert!(
        err.contains("vendor_filing")
            && err.contains("vendor_agreement")
            && err.contains("vendor_data_source"),
        "unknown field 错误的 Supported 清单含三键: {err}"
    );
}
