//! 面板声明面：UI 清单 + 内嵌资源（单 DLL 零外部文件，夹具同款形态）。
//!
//! 页面四分区（状态/外观/行为/动作）经宿主 `plugins.native.call` 直调壳工具
//! （query / act / launch / quit / auto_start，裸名；auto_start 写壳配置不走
//! 桌宠，监督器停着也能切）；资源经 [`resource`] 按名取用，`np_ui_resource`
//! 导出在 `lib.rs`。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::native_plugin::NpUiResource;

pub(crate) const INDEX_HTML: &str = include_str!("ui/index.html");
pub(crate) const STYLE_CSS: &str = include_str!("ui/style.css");
pub(crate) const APP_JS: &str = include_str!("ui/app.js");

/// UI 清单 JSON（宿主装载期 `parse_ui_manifest` 解析校验；进程生命周期稳定）。
///
/// `version` 进资源 URL 缓存参数 `?v=`（宿主 iframeSrc 拼接）——**改页面
/// 资源必 bump crate 版本号**，否则浏览器缓存旧页。
pub const MANIFEST_JSON: &str = concat!(
    r#"{
  "version": ""#,
    env!("CARGO_PKG_VERSION"),
    r#"",
  "title": "桌宠",
  "nav_label": "桌宠",
  "sections": [
    {"id": "status", "label": "状态", "icon": "🐾", "entry": true},
    {"id": "look", "label": "外观", "icon": "🎨"},
    {"id": "behavior", "label": "行为", "icon": "🏃"},
    {"id": "actions", "label": "动作", "icon": "✨"}
  ],
  "ui_tool_scope": "write"
}"#,
);

/// 资源注册表（名 → (mime, 内容)；BTreeMap 确定性遍历）。
fn resources() -> &'static BTreeMap<&'static str, (&'static str, &'static str)> {
    static TABLE: OnceLock<BTreeMap<&'static str, (&'static str, &'static str)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        BTreeMap::from([
            ("index.html", ("text/html", INDEX_HTML)),
            ("style.css", ("text/css", STYLE_CSS)),
            ("app.js", ("text/javascript", APP_JS)),
        ])
    })
}

/// 资源名 → `NpUiResource` JSON（base64 编码上行）；未知名 = None（宿主 404）。
pub fn resource(name: &str) -> Option<String> {
    let (mime, body) = resources().get(name)?;
    use base64::Engine as _;
    let envelope = NpUiResource {
        mime: (*mime).to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(body),
    };
    Some(serde_json::to_string(&envelope).unwrap_or_default())
}

#[cfg(test)]
mod tests;
