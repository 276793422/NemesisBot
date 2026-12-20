//! 面板声明面测试：清单可解析且结构正确、资源信封可解码且与内嵌源一致。

use base64::Engine as _;

use super::{APP_JS, INDEX_HTML, MANIFEST_JSON, STYLE_CSS};
use crate::native_plugin::{NpUiResource, UiToolScope, parse_ui_manifest};

#[test]
fn manifest_parses_with_expected_shape() {
    let m = parse_ui_manifest(MANIFEST_JSON).expect("清单应可解析");
    assert_eq!(m.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(m.title, "桌宠");
    assert_eq!(m.nav_label.as_deref(), Some("桌宠"));
    assert_eq!(m.ui_tool_scope, UiToolScope::Write);

    let ids: Vec<&str> = m.sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["status", "look", "behavior", "actions"]);
    let entries: Vec<&str> = m
        .sections
        .iter()
        .filter(|s| s.entry)
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(entries, vec!["status"], "只有 status 是默认分区");
    for s in &m.sections {
        assert!(!s.label.is_empty());
        assert!(s.icon.chars().count() <= 8, "icon {} 超过 8 字符", s.icon);
    }
    assert_eq!(m.sections[0].icon, "🐾");
}

#[test]
fn resources_round_trip_to_embedded_sources() {
    for (name, mime, body) in [
        ("index.html", "text/html", INDEX_HTML),
        ("style.css", "text/css", STYLE_CSS),
        ("app.js", "text/javascript", APP_JS),
    ] {
        let raw = super::resource(name).unwrap_or_else(|| panic!("{name} 应在注册表"));
        let envelope = NpUiResource::parse(&raw).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(envelope.mime, mime);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(envelope.data_base64)
            .unwrap_or_else(|e| panic!("{name} base64 解码失败: {e}"));
        assert_eq!(
            String::from_utf8(decoded).unwrap_or_default(),
            body,
            "{name} 解码内容应与内嵌源逐字节一致"
        );
    }
}

#[test]
fn unknown_resource_name_is_none() {
    assert!(super::resource("nope.css").is_none());
    assert!(super::resource("").is_none());
}
