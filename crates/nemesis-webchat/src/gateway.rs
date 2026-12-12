//! OpenAI 兼容网关：axum 路由 + 全局串行 worker + 有界队列。
//!
//! 形态纪律：
//! - **只绑 loopback**（浏览器会话承载宿主登录态，不暴露非本机）。
//! - **全局串行**：一个 worker，站点间也串行（网页站对同账号并发敏感）；
//!   队列满 = 503 背压（openai lane 自然重试）。
//! - 流式请求先等**第一个事件**再决定响应形态：失败在流开启前 = 直接
//!   HTTP 错误状态（openai lane 可按语义处置）；流开启后失败 = 单个标准
//!   错误事件 + 流终止（**无 [DONE]**——消费 lane 把「断流无终态」判可
//!   重试 Timeout，失败流正应重试；带 error 的 data 事件供日志面归因）。
//! - 成功流以 `data: [DONE]` 哨兵收尾——哨兵缺不得。
//! - worker panic 被 `catch_unwind` 兜住 → 500 api_error（不毒死 worker
//!   循环，下一个 turn 照常）。
//! - 客户端断开（handler task 被 axum 丢弃 → events receiver 掉）→
//!   engine 的 cancelled 闭包在步边界感知 → 尽力点停止钮后取消 turn
//!   （Cancelled 499 只在内部流转，永不投影 HTTP 面）。
//! - 无 usage 字段（网页站不暴露 token；假零污染 token 预算记账）。
//! - handler 统一绝对预算 `(cap+1) × (max_turn_ms + 60s)`：前序积压全
//!   部到顶 + 自己一整轮 + 缓冲；超预算 = 504 timeout_error。

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::AUTHORIZATION;
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::response::Response;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use futures::FutureExt;
use futures::stream::{self, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::adapter::AdapterSpec;
use crate::config::WebChatConfig;
use crate::engine::{Engine, TurnOutput};
use crate::error::{ErrorKind, WebChatError};
use crate::openai;

/// worker → handler 的单 turn 事件流。
#[derive(Debug, Clone)]
pub(crate) enum TurnEvent {
    Delta(String),
    Done(TurnOutput),
    Failed(WebChatError),
}

/// 排队 job（worker 逐个消费；events 是回执通道——receiver 掉 = 客户端
/// 断开，worker 侧 `is_closed` 感知取消）。
pub(crate) struct TurnJob {
    pub site: String,
    /// 变体段（单变体站点 = 空串）。
    pub variant: String,
    pub prompt: String,
    pub events: mpsc::UnboundedSender<TurnEvent>,
}

/// 请求 model → (site, variant) 路由表条目。
#[derive(Debug, Clone)]
pub(crate) struct ModelRoute {
    pub site: String,
    pub variant: String,
}

/// 路由装配产物（assemble 纯函数产出；GatewayState 持 Arc 共享——引擎
/// 归 worker 任务独占，不进 state）。
#[derive(Debug)]
pub(crate) struct Routes {
    /// 可路由模型条目（含裸站点别名 → 缺省变体）。
    pub routes: HashMap<String, ModelRoute>,
    /// 在册但不可路由的变体（key = 归一模型名；value = 诚实原因）。
    pub unroutable: HashMap<String, String>,
    /// 禁用站点 id。
    pub disabled: Vec<String>,
    /// /v1/models 投影（只含可路由条目；裸别名可路由但不列——文档模型
    /// 名用显式变体形）。
    pub models: Vec<Value>,
    /// 启用站点 id（healthz 投影）。
    pub sites: Vec<String>,
    /// 全部已装载站点 id（lookup 站点段最长匹配面）。
    pub all_sites: Vec<String>,
    /// site → 输入上限字符数（flatten 闸）。
    pub input_caps: HashMap<String, usize>,
}

/// 模型路由裁决。
#[derive(Debug)]
pub(crate) enum Lookup {
    Found {
        site: String,
        variant: String,
    },
    Unknown,
    /// 变体在册但不可路由（400 带校准指引）。
    Unroutable(String),
    /// 站点被 config.sites 禁用（400 带站点名）。
    Disabled(String),
}

impl Routes {
    pub(crate) fn lookup(&self, model_name: &str) -> Lookup {
        let key = openai::normalize_model(model_name);
        if let Some(r) = self.routes.get(&key) {
            return Lookup::Found {
                site: r.site.clone(),
                variant: r.variant.clone(),
            };
        }
        // 站点段 = 最长匹配的已登记 site id（site id 自 BUG-20261211-032
        // 起校验不含 '-'；最长匹配仍保留——站点归属判定不依赖首个 '-'
        // 切分，是比 split_model_id 更一般的防御形态）。
        let seg = openai::variant_of_model(model_name);
        let site = self
            .all_sites
            .iter()
            .filter(|s| {
                let sv: &str = s.as_str();
                seg == sv || seg.strip_prefix(&format!("{sv}-")).is_some()
            })
            .max_by_key(|s| s.len())
            .cloned();
        let Some(site) = site else {
            return Lookup::Unknown;
        };
        if self.disabled.iter().any(|d| d == &site) {
            return Lookup::Disabled(site);
        }
        if let Some(reason) = self.unroutable.get(&key) {
            return Lookup::Unroutable(reason.clone());
        }
        Lookup::Unknown
    }
}

/// 路由装配（纯函数，测试直测）：启用站点 × **可路由变体**（toggle 或
/// default = true）；裸站点别名 → 缺省变体（config 显式 > 适配器
/// default=true > 首个可路由变体）；config 显式指向不可路由变体 = 装配
/// loud Err（半坏的别名表不如不装配）。
pub(crate) fn assemble(cfg: &WebChatConfig, adapters: &[AdapterSpec]) -> Result<Routes, String> {
    let mut routes: HashMap<String, ModelRoute> = HashMap::new();
    let mut unroutable: HashMap<String, String> = HashMap::new();
    let mut disabled: Vec<String> = Vec::new();
    let mut models: Vec<Value> = Vec::new();
    let mut sites: Vec<String> = Vec::new();
    let mut all_sites: Vec<String> = Vec::new();
    let mut input_caps: HashMap<String, usize> = HashMap::new();

    for a in adapters {
        all_sites.push(a.site.id.clone());
        input_caps.insert(a.site.id.clone(), a.input.max_chars);
        if !cfg.site_enabled(&a.site.id) {
            tracing::info!(
                "[webchat] 站点 {} 已禁用（config.sites.enabled=false）",
                a.site.id
            );
            disabled.push(a.site.id.clone());
            continue;
        }
        let routable = a.routable_variants();
        if routable.is_empty() {
            // 单变体站点：裸形态即可路由。
            let model = format!("webchat/{}", a.site.id);
            routes.insert(
                model.clone(),
                ModelRoute {
                    site: a.site.id.clone(),
                    variant: String::new(),
                },
            );
            models.push(model_entry(&model));
        } else {
            for v in &routable {
                let model = openai::model_id(&a.site.id, v);
                routes.insert(
                    model.clone(),
                    ModelRoute {
                        site: a.site.id.clone(),
                        variant: v.clone(),
                    },
                );
                models.push(model_entry(&model));
            }
            // 不可路由在册变体 → 诚实原因表（路由到它 400 带校准指引）。
            for name in a.variant_ids() {
                if let Some(reason) = a.unroutable_reason(&name) {
                    unroutable.insert(openai::model_id(&a.site.id, &name), reason);
                }
            }
            // 裸别名 → 缺省变体（config 显式 > 适配器 default > 首个可路由）。
            let configured = cfg
                .sites
                .get(&a.site.id)
                .map(|s| s.default_variant.trim().to_string())
                .filter(|s| !s.is_empty());
            let variant = match configured {
                Some(cv) => {
                    if !routable.contains(&cv) {
                        return Err(format!(
                            "config sites.{}.default_variant 指向不可路由变体 {cv:?}（可路由：{routable:?}）",
                            a.site.id
                        ));
                    }
                    cv
                }
                None => a
                    .default_variant_id()
                    .unwrap_or_else(|| routable[0].clone()),
            };
            routes.insert(
                format!("webchat/{}", a.site.id),
                ModelRoute {
                    site: a.site.id.clone(),
                    variant,
                },
            );
        }
        sites.push(a.site.id.clone());
    }
    if models.is_empty() {
        return Err(
            "无启用站点或启用站点均无可路由变体（config.sites.enabled 与适配器变体校准检查）"
                .to_string(),
        );
    }
    sites.sort();
    all_sites.sort();
    Ok(Routes {
        routes,
        unroutable,
        disabled,
        models,
        sites,
        all_sites,
        input_caps,
    })
}

pub struct GatewayState {
    cfg: WebChatConfig,
    jobs: mpsc::Sender<TurnJob>,
    routes: Arc<Routes>,
}

/// 网关主入口（commands::webchat 调用）。阻塞至停机（Ctrl+C 优雅关停）。
pub async fn serve(
    home: PathBuf,
    cfg: WebChatConfig,
    adapters: Vec<AdapterSpec>,
) -> Result<(), String> {
    check_loopback_bind(&cfg.server.bind)?;

    let engine = Arc::new(Engine::new(&home, cfg.clone(), adapters.clone()));
    // 浏览器预检：可执行文件解析不了 = 启动 loud 失败（不留到首个 turn
    // 深处炸 403——用户马上能看到装浏览器/改配置的指引）。
    engine
        .precheck_browser()
        .map_err(|e| format!("浏览器预检失败：{e}"))?;

    let routes = Arc::new(assemble(&cfg, &adapters)?);

    // 有界队列 + 全局串行 worker（receiver 归 worker 独有——无锁收件）。
    let cap = cfg.queue.effective_cap();
    let (jobs_tx, jobs_rx) = mpsc::channel::<TurnJob>(cap);
    tokio::spawn(worker_loop(engine, jobs_rx));

    let bind = cfg.server.bind.clone();
    let token_on = !cfg.server.token.is_empty();
    let model_count = routes.models.len();
    let state = Arc::new(GatewayState {
        cfg,
        jobs: jobs_tx,
        routes,
    });

    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .map_err(|e| format!("绑定 {bind}: {e}"))?;
    tracing::info!(
        "[webchat] 网关就绪 http://{bind}（模型 {model_count} 个；串行队列 cap {cap}；token 鉴权{}）",
        if token_on { "开" } else { "关" }
    );
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("[webchat] Ctrl+C，网关关停");
        })
        .await
        .map_err(|e| format!("axum serve: {e}"))?;
    Ok(())
}

/// loopback-only 绑定校验（纯函数）：host 段取末个 `:` 前，IPv6 形态剥
/// 方括号，名形大小写归一。
pub(crate) fn check_loopback_bind(bind: &str) -> Result<(), String> {
    let host = bind.rsplit_once(':').map(|(h, _)| h).unwrap_or(bind);
    let host_norm = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if matches!(host_norm.as_str(), "127.0.0.1" | "::1" | "localhost") {
        Ok(())
    } else {
        Err(format!(
            "webchat 网关只允许 loopback 绑定（当前 {bind}）：浏览器会话承载宿主登录态，不暴露非本机"
        ))
    }
}

/// 路由装配（测试用同款入口；serve 内部同源）。
pub(crate) fn router(state: Arc<GatewayState>) -> Router {
    Router::new()
        .route("/v1/models", get(models_handler))
        .route("/v1/chat/completions", post(completions_handler))
        .route("/healthz", get(healthz_handler))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .with_state(state)
}

// ----------------------------------------------------------------------
// worker
// ----------------------------------------------------------------------

async fn worker_loop(engine: Arc<Engine>, mut rx: mpsc::Receiver<TurnJob>) {
    while let Some(job) = rx.recv().await {
        process_job(&engine, job).await;
    }
    tracing::info!("[webchat] worker 退出（队列通道关闭）");
}

/// 单 turn 执行：事件转发 + 取消感知（receiver 掉 = 客户端断开）+
/// panic 兜底（AssertUnwindSafe——run_turn 内部全是 owned 状态，panic
/// 后 tokio Mutex 不毒化、浏览器会话由下轮 is_alive 检查裁决）。
async fn process_job(engine: &Arc<Engine>, job: TurnJob) {
    tracing::info!(
        "[webchat] turn 开始 site={} variant={} prompt={} chars",
        job.site,
        if job.variant.is_empty() {
            "（缺省）"
        } else {
            &job.variant
        },
        job.prompt.chars().count()
    );
    let t0 = std::time::Instant::now();
    let delta_tx = job.events.clone();
    let mut fwd = move |d: &str| {
        // receiver 已掉（客户端断开）= 发送失败诚实丢弃；engine 侧
        // cancelled 闭包会在步边界停车。
        let _ = delta_tx.send(TurnEvent::Delta(d.to_string()));
    };
    let cancel_tx = job.events.clone();
    let cancelled = move || cancel_tx.is_closed();
    let fut = engine.run_turn(&job.site, &job.variant, &job.prompt, &mut fwd, &cancelled);
    let ev = match AssertUnwindSafe(fut).catch_unwind().await {
        Ok(Ok(o)) => {
            tracing::info!(
                "[webchat] turn 完成 site={} {}ms {} chars（interrupted={}）",
                job.site,
                t0.elapsed().as_millis(),
                o.content.chars().count(),
                o.interrupted
            );
            TurnEvent::Done(o)
        }
        Ok(Err(e)) => {
            tracing::warn!("[webchat] turn 失败 site={}: {e}", job.site);
            TurnEvent::Failed(e)
        }
        Err(p) => {
            let msg = panic_message(&p);
            tracing::error!("[webchat] turn panic site={}：{msg}", job.site);
            TurnEvent::Failed(WebChatError::internal(format!(
                "turn panic（网关兜底接住）: {msg}"
            )))
        }
    };
    let _ = job.events.send(ev);
}

fn panic_message(p: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知 panic 载荷".to_string()
    }
}

// ----------------------------------------------------------------------
// handlers
// ----------------------------------------------------------------------

async fn models_handler(State(st): State<Arc<GatewayState>>) -> Json<Value> {
    Json(json!({ "object": "list", "data": st.routes.models.clone() }))
}

async fn healthz_handler(State(st): State<Arc<GatewayState>>) -> Json<Value> {
    Json(json!({ "ok": true, "sites": st.routes.sites }))
}

#[allow(clippy::too_many_lines)]
async fn completions_handler(
    State(st): State<Arc<GatewayState>>,
    payload: Result<
        Json<crate::openai::ChatCompletionRequest>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Response {
    let Json(req) = match payload {
        Ok(p) => p,
        Err(rej) => {
            return err_resp(&WebChatError::bad_request(format!(
                "请求体解析失败：{}",
                rej.body_text()
            )));
        }
    };

    // 模型路由（归一形精确匹配；未知/不可路由/禁用分别诚实 400）。
    let model_echo = openai::normalize_model(&req.model);
    let (site, variant) = match st.routes.lookup(&req.model) {
        Lookup::Found { site, variant } => (site, variant),
        Lookup::Disabled(s) => {
            return err_resp(&WebChatError::bad_request(format!(
                "模型 {model_echo} 所属站点 {s} 已在 config.sites 禁用"
            )));
        }
        Lookup::Unroutable(reason) => return err_resp(&WebChatError::bad_request(reason)),
        Lookup::Unknown => {
            let mut avail: Vec<&String> = st.routes.routes.keys().collect();
            avail.sort();
            let list = avail
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            return err_resp(&WebChatError::bad_request(format!(
                "未知模型 {:?}；可用：{list}",
                req.model
            )));
        }
    };

    // 拍平（超限诚实 400 不截断）。
    let max_chars = st.routes.input_caps.get(&site).copied().unwrap_or(60_000);
    let prompt = match crate::flatten::flatten_messages(&req.to_flat(), max_chars) {
        Ok(p) => p,
        Err(e) => return err_resp(&WebChatError::bad_request(e.reason)),
    };

    // 入队（满 → 503 背压；通道关 → 500）。
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<TurnEvent>();
    let job = TurnJob {
        site,
        variant,
        prompt,
        events: ev_tx,
    };
    if let Err(e) = st.jobs.try_send(job) {
        return match e {
            mpsc::error::TrySendError::Full(_) => err_resp(&WebChatError::busy(format!(
                "网关队列已满（cap {}）：串行 turn 进行中，请稍后重试",
                st.cfg.queue.effective_cap()
            ))),
            mpsc::error::TrySendError::Closed(_) => {
                err_resp(&WebChatError::internal("worker 已停止（网关关停中）"))
            }
        };
    }

    // 统一绝对预算：(cap+1) 轮 turn 时长（前序积压全部到顶 + 自己一整
    // 轮 + 缓冲）。队列等待与流式收尾共用同一 deadline。
    let cap = st.cfg.queue.effective_cap();
    let budget_one = st.cfg.turn.max_turn_ms.saturating_add(60_000);
    let deadline = tokio::time::Instant::now()
        + Duration::from_millis(budget_one.saturating_mul(cap.saturating_add(1) as u64));
    let first = match tokio::time::timeout_at(deadline, ev_rx.recv()).await {
        Err(_) => {
            return err_resp(&WebChatError::handler_timeout(
                "等待 turn 超预算（队列积压或前序 turn 过长）",
            ));
        }
        Ok(None) => return err_resp(&WebChatError::internal("worker 已停止")),
        Ok(Some(ev)) => ev,
    };
    handle_completion(req.stream, model_echo, first, ev_rx, deadline).await
}

/// 首事件之后的完成收尾（非流式缓冲 / 流式投影）。deadline 是 handler
/// 级绝对预算（含排队等待）。
#[allow(clippy::too_many_lines)]
async fn handle_completion(
    stream_mode: bool,
    model: String,
    first: TurnEvent,
    mut rx: mpsc::UnboundedReceiver<TurnEvent>,
    deadline: tokio::time::Instant,
) -> Response {
    if !stream_mode {
        // 非流式：等 Done（增量丢弃，终局以全量为准）。
        let mut ev = first;
        loop {
            match ev {
                TurnEvent::Delta(_) => {}
                TurnEvent::Done(o) => {
                    return Json(openai::completion_response(
                        &model,
                        &o.content,
                        o.interrupted,
                    ))
                    .into_response();
                }
                TurnEvent::Failed(e) => return err_resp(&e),
            }
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Err(_) => return err_resp(&WebChatError::handler_timeout("等待 turn 超预算")),
                Ok(None) => return err_resp(&WebChatError::internal("worker 已停止")),
                Ok(Some(next)) => ev = next,
            }
        }
    }

    // 流式：按首个事件分臂（失败在流开启前 = 直接 HTTP 错误状态；转瞬
    // 完成 = 全量 content 一块 + [DONE] 收尾）。
    match first {
        TurnEvent::Failed(e) => err_resp(&e),
        TurnEvent::Done(o) => {
            let body = sse_final_only(model, o.content, o.interrupted);
            Sse::new(body)
                .keep_alive(KeepAlive::default())
                .into_response()
        }
        TurnEvent::Delta(s) => {
            let head = openai::role_chunk_payload(&model);
            let first_payload = openai::content_chunk_payload(&model, &s);
            // Arc clone 在 async move 块外完成（async move 直接搬外层闭
            // 包捕获的 String 会撞 FnMut 的 move-out 禁令）。
            let model_arc = Arc::new(model);
            let rest = stream::unfold(
                (rx, SsePhase::Normal, model_arc),
                move |(mut rx, phase, m): (
                    mpsc::UnboundedReceiver<TurnEvent>,
                    SsePhase,
                    Arc<String>,
                )| {
                    // Arc clone 在 async move 块外完成。
                    let m2 = Arc::clone(&m);
                    async move {
                        if phase == SsePhase::Finished {
                            return None;
                        }
                        // deadline 超时折算成 Failed 事件走同一条投影路
                        //（超时归 handler_timeout 504）。
                        let tail = match tokio::time::timeout_at(deadline, rx.recv()).await {
                            Err(_) => Some(TurnEvent::Failed(WebChatError::handler_timeout(
                                "等待 turn 超总预算（队列积压或前序 turn 过长）",
                            ))),
                            Ok(t) => t,
                        };
                        let (events, next) = project(tail, m2.as_str(), phase);
                        Some((
                            stream::iter(
                                events
                                    .into_iter()
                                    .map(Ok::<Event, std::convert::Infallible>),
                            ),
                            (rx, next, m),
                        ))
                    }
                },
            )
            .flatten();
            let body = stream::once(async {
                Ok::<Event, std::convert::Infallible>(Event::default().data(head))
            })
            .chain(stream::once(async move {
                Ok(Event::default().data(first_payload))
            }))
            .chain(rest);
            Sse::new(body)
                .keep_alive(KeepAlive::default())
                .into_response()
        }
    }
}

/// SSE 相位机：终局收尾经 stop 块 → [DONE] 哨兵两步；流中失败 = 单个
/// 标准错误事件后**直接终止（无 [DONE]）**——消费 lane 把「断流无终态」
/// 判可重试，失败流正应如此。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SsePhase {
    Normal,
    /// 已发 stop 块，待 [DONE]。
    DonePending,
    Finished,
}

/// 流投影（纯函数，测试直测）：单个尾部事件 → SSE 事件组 + 下一相位。
fn project(tail: Option<TurnEvent>, model: &str, phase: SsePhase) -> (Vec<Event>, SsePhase) {
    match (tail, phase) {
        (_, SsePhase::Finished) => (Vec::new(), SsePhase::Finished), // unfold 不再询问
        (None, SsePhase::DonePending) => (vec![done_sentinel_event()], SsePhase::Finished),
        // worker 消失（通道关）：诚实错误事件收尾，不发 [DONE]。
        (None, SsePhase::Normal) => (
            vec![
                Event::default().data(openai::stream_error_payload(&WebChatError::internal(
                    "worker 已停止（网关关停中）",
                ))),
            ],
            SsePhase::Finished,
        ),
        (Some(TurnEvent::Delta(s)), ph) => (
            vec![Event::default().data(openai::content_chunk_payload(model, &s))],
            ph,
        ),
        (Some(TurnEvent::Done(o)), SsePhase::Normal) => (
            vec![Event::default().data(openai::finish_chunk_payload(model, o.interrupted))],
            SsePhase::DonePending,
        ),
        // 防御臂：Done 后再 Done = 直接哨兵。
        (Some(TurnEvent::Done(_)), SsePhase::DonePending) => {
            (vec![done_sentinel_event()], SsePhase::Finished)
        }
        (Some(TurnEvent::Failed(e)), _) => (
            vec![Event::default().data(openai::stream_error_payload(&e))],
            SsePhase::Finished,
        ),
    }
}

fn done_sentinel_event() -> Event {
    Event::default().data("[DONE]")
}

/// 转瞬完成（流式请求在首 delta 前收到 Done）的 SSE 收尾体。
fn sse_final_only(
    model: String,
    content: String,
    interrupted: bool,
) -> impl futures::Stream<Item = Result<Event, std::convert::Infallible>> {
    let note = if interrupted {
        openai::INTERRUPT_NOTE.to_string()
    } else {
        content
    };
    let stop = Event::default().data(openai::chunk_payload(
        &model,
        json!({ "content": note }),
        json!("stop"),
    ));
    stream::once(async move { Ok(stop) }).chain(stream::once(async { Ok(done_sentinel_event()) }))
}

// ----------------------------------------------------------------------
// 鉴权与小件
// ----------------------------------------------------------------------

async fn auth(State(st): State<Arc<GatewayState>>, req: Request, next: Next) -> Response {
    let tok = &st.cfg.server.token;
    if !tok.is_empty() {
        let ok = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == format!("Bearer {tok}"));
        if !ok {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": {
                        "message": "未授权：Authorization Bearer token 不匹配",
                        "type": "invalid_request_error",
                        "code": "invalid_api_key",
                    }
                })),
            )
                .into_response();
        }
    }
    next.run(req).await
}

fn err_resp(e: &WebChatError) -> Response {
    // Cancelled 永不上 HTTP 面（499 非法定标准码）；竞态窗口（客户端已
    // 断但 handler 仍在收尾）落 500 诚实描述。
    let e = if e.kind == ErrorKind::Cancelled {
        WebChatError::internal("turn 已取消（客户端断开或网关关停）")
    } else {
        e.clone()
    };
    (
        StatusCode::from_u16(e.kind.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(e.openai_body()),
    )
        .into_response()
}

fn model_entry(model: &str) -> Value {
    json!({
        "id": model,
        "object": "model",
        "created": 0,
        "owned_by": "webchat",
    })
}

#[cfg(test)]
mod tests;
