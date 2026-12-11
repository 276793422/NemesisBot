//! lane hook 槽行为测试：缺席 loud 报错 / 注入构造 / 摘除恢复。
//!
//! hook 是进程级单槽（RwLock 可重设）——用例结束时必须恢复原状
//! （守卫结构兜底），防并行测试面互相污染其他用例的构造环境。

use crate::factory::{FactoryConfig, ProviderType, create_provider, resolve_provider_selection};
use crate::lane_hook::{construct_webchat_provider, set_webchat_lane_hook};
use crate::router::LLMProvider;
use crate::types::{ChatOptions, LLMResponse, Message};

/// 最小 fake provider：只证明 hook 闭包的产物能原样穿出工厂。
struct FakeProvider {
    tag: String,
}

#[async_trait::async_trait]
impl LLMProvider for FakeProvider {
    async fn chat(
        &self,
        _messages: &[Message],
        _tools: &[crate::types::ToolDefinition],
        _model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, crate::failover::FailoverError> {
        Ok(LLMResponse {
            content: self.tag.clone(),
            tool_calls: Vec::new(),
            finish_reason: "stop".to_string(),
            usage: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }

    fn default_model(&self) -> &str {
        "webchat/deepseek-chat"
    }

    fn name(&self) -> &str {
        "fake-webchat"
    }
}

/// hook 槽是进程级单点——触及它的用例必须互斥（cargo test 默认并行，
/// 置空/注入会互相抹掉对方的槽状态）。锁内先置空再注入；守卫 drop 时
/// 摘除 hook 并释放锁。
static HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 测试守卫：持有互斥锁 + drop 时摘除 hook（防止用例残留污染后续用例）。
struct HookGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}
impl Drop for HookGuard {
    fn drop(&mut self) {
        set_webchat_lane_hook(None);
    }
}

fn acquire_hook_guard() -> HookGuard {
    let lock = HOOK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    set_webchat_lane_hook(None);
    HookGuard { _lock: lock }
}

fn fake_hook() -> crate::lane_hook::WebChatLaneHook {
    std::sync::Arc::new(|_cfg: &FactoryConfig| {
        let provider: std::sync::Arc<dyn LLMProvider> = std::sync::Arc::new(FakeProvider {
            tag: "via-hook".to_string(),
        });
        Ok(provider)
    })
}

#[tokio::test]
async fn hook_absent_loud_error_mentions_gateway() {
    let _guard = acquire_hook_guard();

    let cfg = FactoryConfig {
        llm_ref: "webchat/deepseek-chat".to_string(),
        protocol: "webchat".to_string(),
        ..Default::default()
    };
    // Arc<dyn LLMProvider> 无 Debug → 先 map(|_| ()) 归一再 expect_err。
    let err = create_provider(&cfg)
        .map(|_| ())
        .expect_err("hook 缺席必须报错");
    assert!(
        err.contains("webchat 通道仅在 gateway 进程可用"),
        "err: {err}"
    );
    // 引导文本指向两个替代面（gateway / 独立子命令）
    assert!(err.contains("webchat <site>"), "err: {err}");
}

#[tokio::test]
async fn hook_present_constructs_injected_provider() {
    let _guard = acquire_hook_guard();
    set_webchat_lane_hook(Some(fake_hook()));

    let cfg = FactoryConfig {
        llm_ref: "webchat/deepseek-chat".to_string(),
        protocol: "webchat".to_string(),
        ..Default::default()
    };
    let provider = create_provider(&cfg).expect("hook 在场应构造成功");
    assert_eq!(provider.name(), "fake-webchat");
    let resp = provider
        .chat(&[], &[], "webchat/deepseek-chat", &ChatOptions::default())
        .await
        .expect("chat 应成功");
    assert_eq!(resp.content, "via-hook");
}

#[tokio::test]
async fn construct_entry_reports_hook_error_verbatim() {
    let _guard = acquire_hook_guard();
    // hook 自身返回 Err（如站点不识别）→ 原文透传，不吞不改写
    set_webchat_lane_hook(Some(std::sync::Arc::new(|_cfg: &FactoryConfig| {
        Err("unknown site 'nope'".to_string())
    })));

    let cfg = FactoryConfig {
        llm_ref: "webchat/nope-chat".to_string(),
        protocol: "webchat".to_string(),
        ..Default::default()
    };
    let err = create_provider(&cfg)
        .map(|_| ())
        .expect_err("hook Err 必须透传");
    assert_eq!(err, "unknown site 'nope'");
}

#[test]
fn protocol_webchat_resolves_to_provider_type() {
    let cfg = FactoryConfig {
        llm_ref: "webchat/deepseek-chat".to_string(),
        protocol: "webchat".to_string(),
        ..Default::default()
    };
    let sel = resolve_provider_selection(&cfg).expect("webchat 协议应解析成功");
    assert_eq!(sel.provider_type, ProviderType::WebChat);
    // 无 HTTP wire：api_base 不做任何默认推断
    assert!(sel.api_base.is_empty());
    // 图片通路表态：webchat 不承载图片字节（穷举 match 已编译器强制）
    assert!(!ProviderType::WebChat.carries_images());
}

#[tokio::test]
async fn construct_entry_direct_error_when_no_hook() {
    let _guard = acquire_hook_guard();
    let cfg = FactoryConfig::default();
    let err = construct_webchat_provider(&cfg)
        .map(|_| ())
        .expect_err("无 hook 应报错");
    assert!(err.contains("gateway"), "err: {err}");
}
