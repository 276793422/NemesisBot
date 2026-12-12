//! `nemesisbot webchat <site>` — 网页聊天驱动网关子命令入口（M1.5 D10：
//! 站点名必填）。
//!
//! 薄封装：全部逻辑在 nemesis-webchat crate（engine/gateway/adapter 等）。
//! 本文件只做 CLI 面（参数传递与站点校验），与 run/acp 同构。

/// 阻塞至网关停机（Ctrl+C）。Err = 装配/绑定/站点校验失败（main.rs 打印并
/// 以退码 1 退出）。`site` 必填：只装配该站点适配器；缺省/错名 = 点名报错
/// 并列出可用站点（报错文案即发现机制）。
pub async fn run(home: &std::path::Path, site: &str, bind: Option<String>) -> Result<(), String> {
    let available =
        nemesis_webchat::adapter::available_site_ids(&home.join("webchat").join("adapters"))?;
    if !available.iter().any(|id| id == site) {
        return Err(format!(
            "未知站点 {site:?}——可用站点: {available:?}\n用法: nemesisbot webchat <site> [--bind 127.0.0.1:15750]"
        ));
    }
    nemesis_webchat::run(home, site.to_string(), bind).await
}
