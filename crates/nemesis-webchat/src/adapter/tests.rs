//! 适配器声明解析/校验/装载测试（独立文件；生产文件只留 `#[cfg(test)] mod tests;`）。

use crate::adapter::{AdapterSpec, BUILTIN_DEEPSEEK_TOML, SelectorList, load_adapters};

fn builtin_spec() -> AdapterSpec {
    toml::from_str(BUILTIN_DEEPSEEK_TOML).expect("内置 deepseek 适配器解析")
}

fn valid_base_toml() -> String {
    r#"
[site]
id = "testsite"
name = "测试站"
url = "https://chat.example.com/"

[input]
selector = "textarea#in"
kind = "textarea"

[send]
enter_to_send = true

[completion]
quiet_ms = 1500

[reply]
selector = ["div.msg", "div.reply"]

[new_chat]
navigate_url = "https://chat.example.com/"

[challenge]
selectors = ["input[type='password']"]
hint = "请先登录"

[model_variants.chat]
quiet_ms = 2000

[model_variants.think]
quiet_ms = 8000
toggle = "button.think"
"#
    .to_string()
}

// ---------------------------------------------------------------------
// SelectorList
// ---------------------------------------------------------------------

/// SelectorList 在适配器 TOML 里只以「字段值」形态出现（裸值不是合法
/// TOML 文档）——独立解析走包装表。
#[derive(serde::Deserialize)]
struct SelectorWrap {
    s: SelectorList,
}

fn parse_selector(src: &str) -> Result<SelectorList, toml::de::Error> {
    toml::from_str::<SelectorWrap>(&format!("s = {src}")).map(|w| w.s)
}

#[test]
fn selector_list_accepts_string_or_array() {
    let one = parse_selector(r#""textarea#x""#).unwrap();
    assert_eq!(one.0, vec!["textarea#x"]);
    let many = parse_selector(r#"["a", "b"]"#).unwrap();
    assert_eq!(many.0, vec!["a", "b"]);
    assert_eq!(many.first(), "a");
}

#[test]
fn selector_list_filters_empty_and_rejects_all_empty() {
    let filtered = parse_selector(r#"["", "  ", "real"]"#).unwrap();
    assert_eq!(filtered.0, vec!["real"]);
    assert!(parse_selector(r#"["", "  "]"#).is_err());
    assert!(parse_selector(r#""  ""#).is_err());
}

// ---------------------------------------------------------------------
// validate
// ---------------------------------------------------------------------

#[test]
fn builtin_deepseek_parses_and_validates() {
    let spec = builtin_spec();
    spec.validate().expect("内置适配器必须自洽");
    assert_eq!(spec.site.id, "deepseek");
    assert!(spec.has_variant("chat"));
    assert!(spec.has_variant("reasoner"));
    assert!(!spec.has_variant("bogus"));
}

#[test]
fn valid_spec_passes_all_checks() {
    let spec: AdapterSpec = toml::from_str(&valid_base_toml()).unwrap();
    spec.validate().expect("合法声明必须通过");
}

/// BUG-20261211-032 回归锁：site.id 必须不含连字符——模型名反解
/// （openai::split_model_id 取首个 '-' 前为 site 段）会把带 '-' 的
/// site id 错位成 site/variant 两段。旧实现 slug_ok 允许 '-'：适配器
/// 装载成功且进 /v1/models，但每次 resolve_site_variant 400（配置面
/// 静默、运行面全断）。变体 key 连字符仍合法（deepseek-chat 形态）。
#[test]
fn validate_rejects_hyphen_in_site_id_but_allows_in_variant_key() {
    let bad_toml = valid_base_toml().replace("id = \"testsite\"", "id = \"my-site\"");
    let bad: AdapterSpec = toml::from_str(&bad_toml).unwrap();
    let err = bad.validate().expect_err("site.id 含连字符必须装配期拒绝");
    assert!(err.contains("连字符"), "报错须点名连字符不变式: {err}");

    // 下划线仍合法（裸站点名形态 webchat/<site> 不经过 '-' 反解）。
    let ok_toml = valid_base_toml().replace("id = \"testsite\"", "id = \"my_site\"");
    let ok: AdapterSpec = toml::from_str(&ok_toml).unwrap();
    ok.validate().expect("下划线 site id 合法");

    // 变体 key 含连字符仍合法（变体段取首个 '-' 后的全部）。
    let v_toml = valid_base_toml()
        .replace("id = \"testsite\"", "id = \"my_site\"")
        .replace(
            "[model_variants.chat]",
            "[model_variants.chat]\n\n[model_variants.reasoner-x]",
        );
    let v: AdapterSpec = toml::from_str(&v_toml).unwrap();
    v.validate().expect("变体 key 含连字符合法");
    assert!(v.has_variant("reasoner-x"));
}

#[test]
fn validate_collects_all_errors_at_once() {
    let bad = r#"
[site]
id = "Bad Slug!"
name = "  "
url = "ftp://nope"

[input]
selector = "textarea"
max_chars = 10

[send]

[completion]

[reply]
selector = "div.msg"

[new_chat]

[challenge]
selectors = "input[type='password']"
hint = "h"
"#;
    let spec: AdapterSpec = toml::from_str(bad).unwrap();
    let err = spec.validate().unwrap_err();
    assert!(err.contains("6 项"), "点名列全：{err}");
    assert!(err.contains("site.id 非法"));
    assert!(err.contains("site.name 为空"));
    assert!(err.contains("site.url 必须 http(s)"));
    assert!(err.contains("input.max_chars 越界"));
    assert!(err.contains("send 需 button 或 enter_to_send"));
    assert!(err.contains("new_chat 需 button 或 navigate_url"));
}

#[test]
fn quiet_ms_bounds_enforced() {
    let mut toml_src = valid_base_toml();
    toml_src = toml_src.replace("quiet_ms = 1500", "quiet_ms = 100");
    let spec: AdapterSpec = toml::from_str(&toml_src).unwrap();
    let err = spec.validate().unwrap_err();
    assert!(err.contains("completion.quiet_ms 越界"));
}

// ---------------------------------------------------------------------
// quiet_ms 三级覆盖 + variant_ids
// ---------------------------------------------------------------------

#[test]
fn quiet_ms_precedence_variant_over_site_over_global() {
    let spec: AdapterSpec = toml::from_str(&valid_base_toml()).unwrap();
    // 变体级覆盖。
    assert_eq!(spec.quiet_ms_for("chat", 9999), 2000);
    assert_eq!(spec.quiet_ms_for("think", 9999), 8000);
    // 变体未写 quiet_ms → 站点级。
    let no_vq = valid_base_toml().replace("quiet_ms = 2000\n", "");
    let spec2: AdapterSpec = toml::from_str(&no_vq).unwrap();
    assert_eq!(spec2.quiet_ms_for("chat", 9999), 1500);
    // 站点也没写 → 全局。
    let none = no_vq.replace("quiet_ms = 1500", "");
    let spec3: AdapterSpec = toml::from_str(&none).unwrap();
    assert_eq!(spec3.quiet_ms_for("chat", 4321), 4321);
}

#[test]
fn variant_ids_sorted_and_has_variant_semantics() {
    let spec: AdapterSpec = toml::from_str(&valid_base_toml()).unwrap();
    assert_eq!(spec.variant_ids(), vec!["chat", "think"]);
    // 空变体表 = 单变体站点：任意变体段都被接受。
    let single = r#"
[site]
id = "solo"
name = "单变体"
url = "https://x.example.com/"

[input]
selector = "textarea"

[send]
enter_to_send = true

[completion]

[reply]
selector = "div.msg"

[new_chat]
navigate_url = "https://x.example.com/"

[challenge]
selectors = "input[type='password']"
hint = "h"
"#;
    let s: AdapterSpec = toml::from_str(single).unwrap();
    assert!(s.has_variant("anything-goes"));
    assert!(s.variant_ids().is_empty());
}

// ---------------------------------------------------------------------
// 变体可路由性（toggle 或 default = true）
// ---------------------------------------------------------------------

#[test]
fn routability_toggle_or_default_only() {
    // valid_base_toml：chat 无 toggle 无 default → 不可路由；think 有
    // toggle → 可路由。
    let spec: AdapterSpec = toml::from_str(&valid_base_toml()).unwrap();
    assert_eq!(spec.routable_variants(), vec!["think".to_string()]);
    assert!(spec.default_variant_id().is_none());
    let reason = spec.unroutable_reason("chat").expect("chat 不可路由");
    assert!(reason.contains("toggle") && reason.contains("default"));
    assert!(spec.unroutable_reason("think").is_none());
    assert!(
        spec.unroutable_reason("bogus").is_none(),
        "不在册变体无 reason"
    );
}

#[test]
fn builtin_deepseek_chat_routable_via_default() {
    let spec = builtin_spec();
    assert_eq!(spec.routable_variants(), vec!["chat".to_string()]);
    assert_eq!(spec.default_variant_id(), Some("chat".to_string()));
    assert!(spec.unroutable_reason("reasoner").is_some());
}

#[test]
fn multiple_defaults_rejected() {
    let bad = valid_base_toml()
        .replace(
            "[model_variants.chat]\nquiet_ms = 2000",
            "[model_variants.chat]\ndefault = true\nquiet_ms = 2000",
        )
        .replace(
            "toggle = \"button.think\"",
            "default = true\ntoggle = \"button.think\"",
        );
    let spec: AdapterSpec = toml::from_str(&bad).unwrap();
    let err = spec.validate().unwrap_err();
    assert!(err.contains("default=true 至多一个"), "{err}");
}

#[test]
fn all_variants_unroutable_rejected() {
    let bad = valid_base_toml().replace("toggle = \"button.think\"", "");
    let spec: AdapterSpec = toml::from_str(&bad).unwrap();
    let err = spec.validate().unwrap_err();
    assert!(err.contains("无可路由变体"), "{err}");
}

// ---------------------------------------------------------------------
// load_adapters
// ---------------------------------------------------------------------

#[test]
fn load_adapters_without_dir_returns_builtin_only() {
    let out = load_adapters(std::path::Path::new("Z:/no/such/dir")).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].site.id, "deepseek");
}

#[test]
fn load_adapters_upserts_by_site_id() {
    let dir = tempfile::tempdir().unwrap();
    // 同 site id 覆盖内置 deepseek：改名字。
    let override_toml = BUILTIN_DEEPSEEK_TOML.replace(
        "name = \"DeepSeek 官网\"",
        "name = \"DeepSeek（本地覆盖）\"",
    );
    assert!(
        override_toml.contains("DeepSeek（本地覆盖）"),
        "替换必须生效"
    );
    std::fs::write(dir.path().join("deepseek.toml"), override_toml).unwrap();
    // 第二个独立站点。
    std::fs::write(dir.path().join("zz-site.toml"), valid_base_toml()).unwrap();

    let out = load_adapters(dir.path()).unwrap();
    assert_eq!(
        out.len(),
        2,
        "同 id 覆盖不追加：{ids:?}",
        ids = out.iter().map(|a| a.site.id.as_str()).collect::<Vec<_>>()
    );
    let ds = out.iter().find(|a| a.site.id == "deepseek").unwrap();
    assert_eq!(ds.site.name, "DeepSeek（本地覆盖）");
}

#[test]
fn load_adapters_rejects_invalid_dir_file() {
    let dir = tempfile::tempdir().unwrap();
    let bad = valid_base_toml().replace("enter_to_send = true", "");
    std::fs::write(dir.path().join("bad.toml"), bad).unwrap();
    let err = load_adapters(dir.path()).unwrap_err();
    assert!(err.contains("bad.toml"), "错误点名文件：{err}");
    assert!(err.contains("send 需 button 或 enter_to_send"));
}

/// BUG-20261226-035：read_dir 非 NotFound 失败（路径是文件）必须 loud 拒，
/// 不得吞成「只有内置」——读不到 ≠ 没有，盘上适配器无声消失 = 半装载。
#[test]
fn load_adapters_dir_path_is_file_is_loud_error() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("adapters");
    std::fs::write(&file_path, "not a dir").unwrap();
    let err = load_adapters(&file_path).unwrap_err();
    assert!(
        err.contains("读适配器目录") && err.contains(file_path.display().to_string().as_str()),
        "错误须点名目录: {err}"
    );
}

/// BUG-20261226-035 对照臂：目录不存在（NotFound）保持「仅内置」合法形态。
#[test]
fn load_adapters_missing_dir_still_tolerated() {
    let dir = tempfile::tempdir().unwrap();
    let out = load_adapters(&dir.path().join("nope")).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].site.id, "deepseek");
}

#[test]
fn builtin_toml_shape_documents_model_names() {
    let spec = builtin_spec();
    // 模型名契约：webchat/deepseek-chat / webchat/deepseek-reasoner。
    assert_eq!(
        crate::openai::model_id(&spec.site.id, "chat"),
        "webchat/deepseek-chat"
    );
    assert_eq!(
        crate::openai::model_id(&spec.site.id, "reasoner"),
        "webchat/deepseek-reasoner"
    );
}
