//! WebChatProvider 测试：纯函数面 + 未知站点诚实报错 + lane hook 集成。
//!
//! 真 turn 路径（浏览器 spawn）不进单测（M2 真站活体）——这里只钉：
//! 拍平映射、错误分诊映射、provider 元数据、解析失败先于浏览器路径。

use crate::webchat::provider::{WebChatProvider, to_flat};
use nemesis_providers::factory::{FactoryConfig, create_provider};
use nemesis_providers::lane_hook::set_webchat_lane_hook;
use nemesis_providers::router::LLMProvider;
use nemesis_providers::types::{ChatOptions, Message};
use nemesis_webchat::WebChatError;
use std::path::PathBuf;
use std::sync::Arc;

fn test_provider() -> WebChatProvider {
    let dir = tempfile::tempdir().unwrap();
    let adapters = nemesis_webchat::adapter::load_adapters(dir.path()).expect("内置适配器必装载");
    let engine = Arc::new(nemesis_webchat::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        nemesis_webchat::WebChatConfig::default(),
        adapters,
    ));
    WebChatProvider::new(engine, "webchat/deepseek-chat".to_string())
}

#[test]
fn to_flat_maps_roles_and_text_content() {
    let messages = vec![
        Message::text("system", "你是助手"),
        Message::text("user", "你好"),
        Message::text("assistant", "你好！"),
    ];
    let flat = to_flat(&messages);
    assert_eq!(flat.len(), 3);
    assert_eq!(flat[0].role, "system");
    assert_eq!(flat[1].text, "你好");
    assert_eq!(flat[2].role, "assistant");
}

#[test]
fn map_err_status_semantics_upstream_terminal_no_retry() {
    // 400 族 → Format 类 Unknown（"status 400: " 前缀 + 200 截断）——HTTP lane 同判。
    let e = WebChatError::bad_request("未知站点");
    let m = crate::webchat::provider::map_err(&e, "webchat/deepseek-chat");
    let msg = format!("{m}");
    assert!(msg.contains("status 400"), "msg: {msg}");
    assert!(msg.contains("未知站点"), "msg: {msg}");
    // 403（人工动作面）→ Forbidden 保留原因原文。
    let e = WebChatError::action_required("请先登录 DeepSeek 网页版");
    let m = crate::webchat::provider::map_err(&e, "webchat/deepseek-chat");
    let msg = format!("{m}");
    assert!(msg.contains("请先登录"), "403 原因须保留: {msg}");
    // 可重试性：403 不可重试（人工动作面重试无意义）。
    assert!(!m.is_retriable(), "Forbidden 不可重试");
    // 502（Upstream）**刻意偏离 HTTP lane 的 Overloaded 可重试判**：
    // webchat turn 非幂等（重试=重跑注入+发送，真站重复发送风险），
    // 前缀化 Unknown 终态不重试、原因直达用户（map_err 文档 = 根修
    // 真相源，2026-12-11 实测批）。
    let e = WebChatError::upstream("站点上游故障");
    let m = crate::webchat::provider::map_err(&e, "webchat/deepseek-chat");
    assert!(!m.is_retriable(), "Upstream 终态不重试");
    let msg = format!("{m}");
    assert!(msg.contains("webchat 驱动失败"), "原因直达用户: {msg}");
    assert!(msg.contains("站点上游故障"), "reason 保留: {msg}");
}

#[test]
fn provider_metadata_surface() {
    let p = test_provider();
    assert_eq!(p.name(), "webchat");
    assert_eq!(p.default_model(), "webchat/deepseek-chat");
    assert!(p.stream_preferred("webchat/deepseek-chat"), "原生流式");
}

#[tokio::test]
async fn chat_unknown_site_errors_before_browser_path() {
    // 未知站点解析在浏览器 spawn 之前失败——诚实 400，无浏览器副作用。
    let p = test_provider();
    let opts = ChatOptions::default();
    let msg = Message::text("user", "你好");
    let err = p
        .chat(&[msg], &[], "webchat/nope-chat", &opts)
        .await
        .expect_err("未知站点必须报错");
    let text = format!("{err}");
    assert!(text.contains("nope"), "点名未知站点: {text}");
    assert!(text.contains("deepseek"), "列可用站点: {text}");
}

/// hook 单槽互斥（lane_hook 同款纪律）。
static HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// RAII 守卫：持锁字段只为 Drop 语义存在（从不读值）。
#[allow(dead_code)]
struct HookGuard(std::sync::MutexGuard<'static, ()>);
impl Drop for HookGuard {
    fn drop(&mut self) {
        set_webchat_lane_hook(None);
    }
}

#[tokio::test]
async fn lane_hook_constructs_native_provider_in_process() {
    let _guard = HookGuard(std::sync::Mutex::lock(&HOOK_LOCK).unwrap_or_else(|p| p.into_inner()));

    let dir = tempfile::tempdir().unwrap();
    let adapters = nemesis_webchat::adapter::load_adapters(dir.path()).expect("内置适配器必装载");
    let engine = Arc::new(nemesis_webchat::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        nemesis_webchat::WebChatConfig::default(),
        adapters,
    ));
    let engine_for_closure = engine.clone();
    set_webchat_lane_hook(Some(Arc::new(move |cfg: &FactoryConfig| {
        let model = if cfg.llm_ref.is_empty() {
            "webchat/deepseek-chat"
        } else {
            &cfg.llm_ref
        };
        let provider: Arc<dyn nemesis_providers::router::LLMProvider> = Arc::new(
            WebChatProvider::new(engine_for_closure.clone(), model.to_string()),
        );
        Ok(provider)
    })));

    let cfg = FactoryConfig {
        llm_ref: "webchat/deepseek-chat".to_string(),
        protocol: "webchat".to_string(),
        ..Default::default()
    };
    let provider = create_provider(&cfg).expect("hook 在场应构造进程内 provider");
    assert_eq!(provider.name(), "webchat");
    assert_eq!(provider.default_model(), "webchat/deepseek-chat");
    // 未知站点经工厂产物诚实报错（解析先于浏览器路径）。
    let opts = ChatOptions::default();
    let err = provider
        .chat(&[], &[], "webchat/nope-chat", &opts)
        .await
        .expect_err("未知站点必须报错");
    assert!(format!("{err}").contains("nope"));
}
