//! 原生插件宿主 LLM 面（HostServices v3 `llm_complete` 的真实调用器 + estop
//! 闸——gateway 装配期 [`install`] 一次注入，进程生命周期有效）。
//!
//! nemesis-plugin 不依赖 web/agent 层——模型链解析、急停拒绝、usage 记账
//! 全部住在注入侧（本模块）；未注入 = 插件调用诚实报 -4 未接线。
//!
//! - **lane 双通道**：`judge`（`config.forge.json` `test.judge_model` →
//!   `agents.small_model` → 主模型回落链，forge `resolve_judge_caller` 同构）
//!   与 `small`（`agents.small_model` → 主模型）。逐臂 warn 降级，全败 =
//!   诚实 Err（-6 + error 信封）。每次调用现解析 provider（模型热切友好）。
//! - **estop 闸**（[`nemesis_plugin::set_llm_estop_gate`]）：急停冻结中 →
//!   vtable -5（机器可读「冻结勿重试」码），调用器不被触达。
//! - **usage 记账**（2026-12-03 裁决 d）：成功调用落 RequestLog（同一真相
//!   源 `insert_request_log`；`provider_type="plugin_llm"`（非空即杂务，
//!   单一判别列），`session_key = plugin:<名>/llm`——对齐
//!   `cluster_rpc:{source}/{task}` 键形态惯例）。实测 usage +
//!   `compute_cost_breakdown` 计价（与 organ-5 主链路同一套公式）；provider
//!   未回传 usage = estimated 注记行（估算值绝不冒充实测入计价）。失败不落
//!   账（成功专用轻量可见性，aux 账本同口径）。
//! - **调用纪律**：单次调用**不重试**（重试策略归插件侧——插件是程序不是
//!   模型，宿主代重试会放大成本且掩盖语义）；空输出按失败；墙钟帽
//!   `timeout_ms`（缺省 120s，钳 ≤600s——provider 单请求口径）；max_tokens
//!   钳 ≤[`nemesis_agent::r#loop::AUX_TITLE_MAX_TOKENS`]（宿主保险丝——
//!   插件传大值不放大花销，WASM llm-complete 同源上限）。
//! - **线程语境**：调用器在插件 FFI 线程上同步执行（契约明示插件不得在
//!   async executor 线程直呼）——装配期捕获 tokio Handle，闭包内
//!   `block_on`；Handle 缺席（装配语境异常）= 调用时诚实 Err。
//!
//! 请求/响应契约（单一真相源 = `nemesis-plugin/src/host_services.rs`
//! `llm_complete` 槽位注释）：请求
//! `{"lane":"judge|small","messages":[{"role","content"}],"max_tokens":N,"timeout_ms":N}`，
//! 响应 `{"content","model","usage":{input_tokens,output_tokens}}` 或
//! `{"error"}`。messages 至少一条；max_tokens > 0；lane 缺省 = judge，
//! 未知 lane loud 拒绝（契约词表外不猜）。

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nemesis_plugin::{LlmCompleteInvoker, set_llm_complete_invoker, set_llm_estop_gate};
use serde::Deserialize;

/// 调用墙钟缺省（杂务量纲；timeout_ms 0/缺席 = 此值）。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// 调用墙钟硬上限（provider 单请求 600s 口径——钳到帽，不拒）。
const MAX_TIMEOUT: Duration = Duration::from_secs(600);
/// 宿主侧并发守卫信号量上限（封住多插件/多线程并发打穿 provider 与预算；
/// 排队等待计入单次调用的 `timeout_ms` 墙钟预算，超时返结构化错误）。
const MAX_CONCURRENT_CALLS: usize = 4;

/// 全局 llm 槽（invoker/estop gate）的测试互斥锁：同一测试二进制内多个
/// 测试装/换/摘同一对全局静态槽，并行会互踩（装槽时序错位 = 别家测试的
/// invoker 被本测试消费）。夹具 e2e（`fixture_native_e2e_tests`）与
/// vtable 单测同锁串行。
#[cfg(test)]
pub(crate) static LLM_SLOT_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// ---------------------------------------------------------------------------
// 请求解析 / 校验 / 投影（纯函数，FFI 之前 fail fast——零模型解析成本）
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct PluginLlmRequest {
    #[serde(default)]
    lane: String,
    messages: Vec<PluginLlmMessage>,
    #[serde(default)]
    max_tokens: Option<i64>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct PluginLlmMessage {
    #[serde(default)]
    role: String,
    #[serde(default)]
    content: String,
}

/// 解析 + 校验（messages 至少一条；max_tokens 在场必须 > 0）。lane 词表
/// 校验归 [`lane_arms`]（解析期不重复报）。
fn parse_llm_request(raw: &str) -> Result<PluginLlmRequest, String> {
    let r: PluginLlmRequest =
        serde_json::from_str(raw).map_err(|e| format!("request JSON 解析失败: {e}"))?;
    if r.messages.is_empty() {
        return Err("messages 至少一条（judge/small 杂务契约）".to_string());
    }
    if let Some(mt) = r.max_tokens
        && mt <= 0
    {
        return Err(format!("max_tokens 必须为正整数（收到 {mt}）"));
    }
    Ok(r)
}

/// messages 投影：system 段并成 system prompt，其余 role 全部并成 user
/// prompt（judge/small 是杂务短任务 lane，多轮平铺即可；`\n\n` 连接）。
fn project_messages(msgs: &[PluginLlmMessage]) -> (String, String) {
    let mut sys: Vec<&str> = Vec::new();
    let mut user: Vec<&str> = Vec::new();
    for m in msgs {
        if m.role.eq_ignore_ascii_case("system") {
            sys.push(&m.content);
        } else {
            user.push(&m.content);
        }
    }
    (sys.join("\n\n"), user.join("\n\n"))
}

/// lane → 模型回落臂序。judge：`test.judge_model` 显式别名（非
/// "small_model"）→ `agents.small_model` → 主模型；small：`agents.small_model`
/// → 主模型。空串臂 = 主模型（resolve 语义同 forge 链）；未知 lane loud Err。
fn lane_arms(
    lane: &str,
    small_model: Option<&str>,
    forge_judge: Option<&str>,
) -> Result<Vec<String>, String> {
    let small = small_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let arms = match lane {
        "" | "judge" => {
            let mut v = Vec::new();
            if let Some(a) = forge_judge
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "small_model")
            {
                v.push(a.to_string());
            }
            if let Some(s) = small {
                v.push(s);
            }
            v.push(String::new());
            v
        }
        "small" => {
            let mut v = Vec::new();
            if let Some(s) = small {
                v.push(s);
            }
            v.push(String::new());
            v
        }
        other => {
            return Err(format!(
                "未知 lane {other:?}（契约词表：judge|small；缺省 judge）"
            ));
        }
    };
    Ok(arms)
}

/// timeout_ms → 墙钟（0/缺席 = 缺省；钳硬上限）。
fn call_timeout(timeout_ms: Option<u64>) -> Duration {
    match timeout_ms {
        Some(0) | None => DEFAULT_TIMEOUT,
        Some(ms) => Duration::from_millis(ms).min(MAX_TIMEOUT),
    }
}

/// 成功响应信封（usage 在场才带——provider 未回传不造数）。
fn success_envelope(
    content: &str,
    model: &str,
    usage: Option<&nemesis_providers::types::UsageInfo>,
) -> String {
    let mut v = serde_json::json!({ "content": content, "model": model });
    if let Some(u) = usage {
        v["usage"] = serde_json::json!({
            "input_tokens": u.prompt_tokens,
            "output_tokens": u.completion_tokens,
        });
    }
    v.to_string()
}

// ---------------------------------------------------------------------------
// 配置读取 + 模型链解析（每次调用现做——模型热切友好）
// ---------------------------------------------------------------------------

/// gateway 配置装载（live 优先，**仅当全局 store 来源就是本装配 home** →
/// 否则 home/config.json；web handler load_config 同构——live 面是 dashboard
/// 写穿的热视图）。来源闸的必要性：GLOBAL_STORE 是进程级 first-wins 单例，
/// 测试世界多装配共存时裸 load_live() 会读到别家装配的 config（连错端点
/// 还不自知，全量套件实录）；生产单装配来源天然匹配，闸零影响。
fn load_gateway_config(home: &Path) -> Result<nemesis_config::Config, String> {
    let cfg_path = home.join("config.json");
    if let Some(cfg) = nemesis_config::load_live_if_source(&cfg_path) {
        return Ok(cfg);
    }
    nemesis_config::load_config(&cfg_path).map_err(|e| format!("config.json 装载失败: {e}"))
}

/// `config.forge.json` `test.judge_model` 读取（judge lane 首臂）。缺席/解析
/// 失败/空值/"small_model" = None（无首臂，直接落 small 链——与 forge
/// `resolve_judge_caller` 同语义；配置读失败不致命，warn 留痕）。
fn read_forge_judge_model(workspace: &Path) -> Option<String> {
    let path = nemesis_path::resolve_forge_config_path_in_workspace(workspace);
    // BUG-20261221-028：read_config_string 剥 BOM（裸读时记事本 BOM →
    // None → judge lane 静默落 small 链；web 侧 resolve_judge_caller 同源走漏斗）。
    let raw = nemesis_utils::fsutil::read_config_string(&path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let m = v
        .get("test")
        .and_then(|t| t.get("judge_model"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "small_model")
        .map(String::from);
    if m.is_none() {
        tracing::debug!(target: "native_plugin", "[native_llm_bridge] judge 首臂缺席（无显式 judge_model），落 small 链");
    }
    m
}

/// 单臂 provider 构造（forge `build_caller_for_ref` 同构：resolve → factory
/// 配置 → create_provider）。空串臂 = 当前默认模型。任一步失败 = Err（臂级
/// 降级由调用方处理）。
fn build_arm_provider(
    cfg: &nemesis_config::Config,
    arm: &str,
    workspace: &Path,
) -> Result<(Arc<dyn nemesis_providers::router::LLMProvider>, String), String> {
    let llm_ref = if arm.is_empty() {
        nemesis_config::get_effective_llm(Some(cfg))
    } else {
        arm.to_string()
    };
    let resolution = nemesis_config::resolve_model_config(cfg, &llm_ref)
        .map_err(|e| format!("模型解析失败（{llm_ref}）: {e}"))?;
    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: resolution.proxy.clone(),
        stream_mode: resolution.stream_mode.clone(),
        cache_breakpoints: resolution.cache_breakpoints,
        extra_body: resolution.extra_body.clone(),
        llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
        api_key: resolution.api_key.clone(),
        api_base: resolution.api_base.clone(),
        workspace: workspace.to_string_lossy().into_owned(),
        connect_mode: resolution.connect_mode,
        protocol: resolution.protocol.clone(),
        timeout_secs: resolution.timeout_secs,
        account_id: String::new(),
        headers: std::collections::HashMap::new(),
    };
    let provider = nemesis_providers::factory::create_provider(&factory_cfg)
        .map_err(|e| format!("provider 构造失败（{llm_ref}）: {e}"))?;
    Ok((provider, resolution.model_name.clone()))
}

/// 单次杂务调用（墙钟帽 + 空输出按失败 + usage 带出）。**不重试**（重试
/// 策略归插件侧，模块文档同文）。
async fn chore_chat(
    provider: Arc<dyn nemesis_providers::router::LLMProvider>,
    model: String,
    system: String,
    user: String,
    max_tokens: Option<i64>,
    timeout: Duration,
) -> Result<(String, String, Option<nemesis_providers::types::UsageInfo>), String> {
    use nemesis_providers::types::{ChatOptions, Message};
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: system.into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: user.into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
    ];
    let options = ChatOptions {
        temperature: Some(0.7),
        max_tokens,
        top_p: None,
        stop: None,
        // 显式禁思考（杂务短输出；与 ForgeProviderBridge 同治理——思考
        // token 计入 max_tokens 只会烧穿预算）。
        reasoning_effort: Some("off".to_string()),
        per_request_extra_body: None,
        extra: std::collections::HashMap::new(),
    };
    let fut = provider.chat(&messages, &[], &model, &options);
    let resp = match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r.map_err(|e| format!("模型调用失败: {e:?}"))?,
        Err(_) => {
            return Err(format!(
                "插件 LLM 调用墙钟超时（>{}s）——宿主不再等待（重试策略归插件侧）",
                timeout.as_secs()
            ));
        }
    };
    if resp.content.trim().is_empty() {
        return Err("模型返回空输出，按失败处理".to_string());
    }
    Ok((resp.content, model, resp.usage))
}

// ---------------------------------------------------------------------------
// usage 记账（裁决 d：键 plugin:<名>/llm；aux 账本同口径的成功专用行）
// ---------------------------------------------------------------------------

/// 成功调用落一条 RequestLog（`insert_request_log` 同一真相源）。形状照
/// aux 账本行（`provider_type="plugin_llm"` 非空即杂务判别列；
/// `session_key = plugin:<名>/llm`）；usage 缺失 = estimated 注记行（字符数
/// + ceil/4 估算、token/计价列全 0——估算值绝不冒充实测入计价）。
fn write_plugin_llm_ledger(
    data_store: Option<&Arc<nemesis_data::DataStore>>,
    plugin: &str,
    model: &str,
    usage: Option<&nemesis_providers::types::UsageInfo>,
    content: &str,
    latency: Duration,
) {
    use nemesis_data::RequestLog;
    let Some(ds) = data_store else { return };
    let session_key = format!("plugin:{plugin}/llm");
    let error_message = match usage {
        Some(_) => None,
        None => {
            let n = content.chars().count();
            let est = (n as u64).div_ceil(4);
            Some(format!(
                "[estimated] plugin_llm: 输出 {n} 字符 ≈ {est} output tokens（估算值不入计价；provider 未回传实测 usage）"
            ))
        }
    };
    let (input_tokens, output_tokens, cache_creation, cache_read, pricing) = if let Some(u) = usage
    {
        let cache_creation = u.cache_creation_tokens.unwrap_or(0);
        let cache_read = u.cache_read_tokens.or(u.cached_tokens).unwrap_or(0);
        let breakdown = ds.compute_cost_breakdown(
            model,
            u.prompt_tokens,
            u.completion_tokens,
            cache_creation,
            cache_read,
        );
        let empty = nemesis_data::CostBreakdown::default();
        let bd = breakdown.as_ref().unwrap_or(&empty);
        (
            u.prompt_tokens,
            u.completion_tokens,
            cache_creation,
            cache_read,
            (
                bd.total_cost_usd,
                bd.pricing_model.clone(),
                bd.input_cost_usd,
                bd.output_cost_usd,
                bd.cache_creation_cost_usd,
                bd.cache_read_cost_usd,
            ),
        )
    } else {
        (0, 0, 0, 0, (0.0, String::new(), 0.0, 0.0, 0.0, 0.0))
    };
    let (
        total_cost_usd,
        pricing_model,
        input_cost_usd,
        output_cost_usd,
        cache_creation_cost_usd,
        cache_read_cost_usd,
    ) = pricing;
    // B74：reasoning 透传（usage 缺失/未上报 = None）。
    let reasoning_tokens = usage.and_then(|u| u.reasoning_tokens);
    let log = RequestLog {
        id: 0,
        trace_id: format!("aux-plugin_llm-{}", chrono::Local::now().timestamp_millis()),
        model: model.to_string(),
        provider_type: "plugin_llm".to_string(),
        input_tokens,
        output_tokens,
        cache_creation_tokens: cache_creation,
        cache_read_tokens: cache_read,
        total_cost_usd,
        latency_ms: latency.as_millis() as i64,
        status_code: 200,
        error_message,
        is_streaming: false,
        created_at: chrono::Local::now().timestamp(),
        pricing_model,
        input_cost_usd,
        output_cost_usd,
        cache_creation_cost_usd,
        cache_read_cost_usd,
        first_token_ms: None,
        session_key,
        reasoning_tokens,
    };
    if let Err(e) = ds.insert_request_log(&log) {
        tracing::warn!(target: "native_plugin", "[native_llm_bridge] plugin llm 账本行写入失败: {e}");
    }
}

// ---------------------------------------------------------------------------
// 装配入口（gateway 装配期调用；进程生命周期一次）
// ---------------------------------------------------------------------------

/// 并发守卫获取：在给定墙钟预算内等待一个信号量许可；RAII 许可在调用
/// 结束（含错误/超时/panic）时自动归还，绝不泄漏。超时诚实报结构化错误
/// （vtable -6 + error 信封，不破坏 v3 错误码契约）。
async fn acquire_concurrency_permit(
    sem: &Arc<tokio::sync::Semaphore>,
    max_concurrent: usize,
    timeout: Duration,
) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
    match tokio::time::timeout(timeout, sem.clone().acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        Ok(Err(_)) => Err("插件 LLM 并发守卫已关闭".to_string()),
        Err(_) => Err(format!(
            "插件 LLM 并发已达上限（{max_concurrent}），等待可用槽位超时（>{}ms）——请稍后重试",
            timeout.as_millis()
        )),
    }
}

/// 注入真实调用器 + estop 闸 + 并发守卫。幂等（重复调用覆盖旧槽——测试友好；
/// 生产 gateway 装配期恰一次）。
pub fn install(
    home: &Path,
    workspace: &Path,
    estop: Arc<nemesis_agent::estop::EstopState>,
    data_store: Option<Arc<nemesis_data::DataStore>>,
) {
    // estop 闸（独立槽——机器可读 -5，冻结优先于一切模型侧成本）。
    let gate_estop = estop.clone();
    set_llm_estop_gate(Some(Arc::new(move || gate_estop.is_engaged())));

    // 并发守卫信号量（全原生插件共享同一杂务面并发上限）。
    let concurrency = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CALLS));

    // 调用器（插件 FFI 线程同步执行——装配期捕获 tokio Handle 供 block_on）。
    let rt = tokio::runtime::Handle::try_current().ok();
    let home = home.to_path_buf();
    let workspace = workspace.to_path_buf();
    let invoker: LlmCompleteInvoker = Arc::new(move |req: &str, plugin: &str| {
        // fail fast 段（解析/校验——零模型成本，不占信号量，运行时语境无关）。
        let parsed = parse_llm_request(req)?;
        let (system, user) = project_messages(&parsed.messages);
        let timeout = call_timeout(parsed.timeout_ms);
        let max_tokens = parsed
            .max_tokens
            .map(|mt| mt.clamp(1, nemesis_agent::r#loop::AUX_TITLE_MAX_TOKENS as i64));

        let handle = rt
            .clone()
            .ok_or_else(|| "宿主无 tokio 运行时语境（装配异常）".to_string())?;
        let home = home.clone();
        let workspace = workspace.clone();
        let data_store = data_store.clone();
        let estop_wait = estop.clone();
        let concurrency = concurrency.clone();
        let plugin = plugin.to_string();
        let lane = parsed.lane.clone();
        handle.block_on(async move {
            let t0 = Instant::now();
            // 并发守卫：排队等待计入本次调用墙钟预算；RAII drop 归还。
            let _permit =
                acquire_concurrency_permit(&concurrency, MAX_CONCURRENT_CALLS, timeout).await?;
            // 排队期间若触发急停，拿到许可后立刻拒之门外（不触达 provider）。
            if estop_wait.is_engaged() {
                return Err("急停冻结中（排队等待并发槽位期间触发 estop）".to_string());
            }
            let remaining = timeout.saturating_sub(t0.elapsed());
            if remaining.is_zero() {
                return Err(format!(
                    "插件 LLM 调用墙钟预算已在并发排队阶段耗尽（>{}s）",
                    timeout.as_secs()
                ));
            }

            let cfg = load_gateway_config(&home)?;
            let forge_judge = read_forge_judge_model(&workspace);
            let small = cfg.agents.small_model.as_deref();
            let arms = lane_arms(&lane, small, forge_judge.as_deref())?;
            let mut last_err = String::new();
            for arm in &arms {
                match build_arm_provider(&cfg, arm, &workspace) {
                    Ok((provider, model)) => {
                        let (content, model, usage) = chore_chat(
                            provider,
                            model,
                            system.clone(),
                            user.clone(),
                            max_tokens,
                            remaining,
                        )
                        .await?;
                        let latency = t0.elapsed();
                        write_plugin_llm_ledger(
                            data_store.as_ref(),
                            &plugin,
                            &model,
                            usage.as_ref(),
                            &content,
                            latency,
                        );
                        return Ok(success_envelope(&content, &model, usage.as_ref()));
                    }
                    Err(e) => {
                        let shown = if arm.is_empty() { "default" } else { arm };
                        tracing::warn!(
                            target: "native_plugin",
                            "[native_llm_bridge] plugin {plugin} lane {lane:?} 臂 {shown:?} 失败: {e}；降下一臂"
                        );
                        last_err = e;
                    }
                }
            }
            Err(format!(
                "杂务模型链不可用（lane {lane:?} 各臂全部失败；末臂: {last_err}）"
            ))
        })
    });
    set_llm_complete_invoker(Some(invoker));
    tracing::info!(
        target: "native_plugin",
        max_concurrent = MAX_CONCURRENT_CALLS,
        "[native_llm_bridge] llm_complete 宿主面已接线（judge/small 双 lane + 并发守卫 + estop 闸 + usage 记账键 plugin:<名>/llm）"
    );
}

#[cfg(test)]
mod tests;
