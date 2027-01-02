//! 站点运行时：浏览器会话生命周期 + per-site tab + turn 管线。
//!
//! 浏览器策略：**一个浏览器实例**（nemesis-browser per-kind 单实例纪律），
//! 各站点一 tab，登录态共享同一专用 profile（`<home>/browser/webchat/
//! browser/<kind>/`——manager 的 `browser` 嵌套是 spawn API 形状，无害）。
//! turn 全局串行（gateway worker 保证 + 本 Mutex 物理兜底），working_tab
//! 指针按 job 切换。
//!
//! 与 driver 的分工：页面级 JS（统一探针/输入注入/mark 戳）走自建
//! browser 级 CdpConn（flatten 子会话 evaluate）；trusted 输入（Enter 发
//! 送/点击）与导航走 `session.act()`——两条连接互不干扰（CDP 多客户端
//! 合法）。`act` 不带 caller 归因（webchat 进程无接管框架操作窗口，归因
//! 窗口只是额外延迟）。
//!
//! turn 管线纪律（每步失败诚实分诊，见 error.rs 状态码语义）：
//! 就绪等待（挑战×2 / 输入框缺席 = 403 人工动作面）→ 注入校验
//! （inputLen>0）→ **发送前 mark**（在场回复节点盖戳 + 回显基线，防「把
//! 自己的 prompt 当答案」）→ 发送生效确认（生成信号/输入清空/新回复节点
//! 任一出现）→ 完成等待（Emitter 稳定窗投递 + 评估连续失败 3 次熔断）。
//! 取消（客户端断开/关停）在每步边界检查，命中尽力点一次停止钮。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nemesis_browser::cdp::{self, CdpConn};
use nemesis_browser::driver::{KeyPhase, WebAction};
use nemesis_browser::manager::{BrowserManager, BrowserPrefs};
use nemesis_browser::session::BrowserSession;
use serde_json::{Value, json};

use crate::adapter::AdapterSpec;
use crate::config::WebChatConfig;
use crate::emitter::{Emitter, Tick};
use crate::error::WebChatError;
use crate::stream::{
    CompletionState, ProbeArgs, Snapshot, Verdict, b64_encode, mark_js, set_input_js, snapshot_js,
};

/// 就绪等待轮询间隔。
const READY_POLL: Duration = Duration::from_millis(250);
/// 发送生效确认轮询间隔与窗口。
const SEND_VERIFY_POLL: Duration = Duration::from_millis(150);
const SEND_VERIFY_WINDOW: Duration = Duration::from_millis(3000);
/// 页面求值连续失败熔断阈值（瞬时抖动容忍，超出 = 站点/CDP 故障 502）。
const EVAL_FAIL_TOLERANCE: u32 = 3;

/// 单 turn 产出。
#[derive(Debug, Clone)]
pub struct TurnOutput {
    pub content: String,
    /// 墙钟到顶的部分输出（诚实注记由 openai.rs 投影层追加）。
    pub interrupted: bool,
    /// 流式期间站点改写过已投递内容（REWRITE_NOTE 已内嵌增量流；终局
    /// 文本本身不含注记）。
    pub rewritten: bool,
}

/// 登录探针结论（M1.5 D7）：免费 snapshot 求值（不发消息不耗额度）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginState {
    /// 输入框在场且无挑战——可发话。
    Ready,
    /// 挑战命中（登录页/人机验证）——需人工处理。
    NeedLogin { hint: String },
    /// 探针失败或页面形态不识别（浏览器未就绪 / 页面加载中 / 站点改版）。
    /// 探针绝不向上抛错——调用方（WSAPI status 投影）拿状态渲染，不炸。
    Unknown(String),
}

/// 站点清单投影（webchat.status 卡片枚举；与独立网关 /v1/models 同源
/// 语义——可路由变体即模型 id，单变体站点裸形态）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct SiteBrief {
    pub id: String,
    pub name: String,
    /// config.toml `[sites.X] enabled`（启用状态单一真相源）。
    pub enabled: bool,
    pub url: String,
    /// 裸 `webchat/<site>` 别名路由到的变体（config 显式 > 适配器 default
    /// > 首个可路由）。
    pub default_variant: String,
    pub routable_variants: Vec<String>,
    /// 完整模型 id 清单（`webchat/<site>-<variant>`；单变体站点 =
    /// `webchat/<site>` 裸形态）。
    pub model_ids: Vec<String>,
}

/// 引擎运行态（浏览器活着才有）。
struct Runtime {
    session: Arc<BrowserSession>,
    conn: Arc<CdpConn>,
    /// site id → page target id。
    site_tabs: HashMap<String, String>,
    /// target id → flatten attach sessionId（evaluate 通道）。
    attach: HashMap<String, String>,
}

pub struct Engine {
    cfg: WebChatConfig,
    /// site id → 适配器（load_adapters 已校验）。
    adapters: HashMap<String, AdapterSpec>,
    manager: BrowserManager,
    /// 浏览器运行态；tokio Mutex（跨 await 持有 = turn 串行的物理保证）。
    rt: tokio::sync::Mutex<Option<Runtime>>,
    /// 登录探针结果缓存：site id → (时刻, 结论)。2s TTL——前端 3s 轮询
    /// 防刷屏（每次求值是页面级 eval，免费但不白做）。
    login_cache: tokio::sync::Mutex<HashMap<String, (Instant, LoginState)>>,
}

impl Engine {
    pub fn new(home: &Path, cfg: WebChatConfig, adapters: Vec<AdapterSpec>) -> Self {
        let mut map = HashMap::new();
        for a in adapters {
            map.insert(a.site.id.clone(), a);
        }
        // 浏览器解析复用 manager 单点（resolve_browser 的解析序 / Gecko 拒绝 /
        // 错误文案单一真相源）；profile 走 webchat 独立子树，与接管框架互不
        // 干扰。prefs_getter 读构造期 config 快照（webchat 进程生命周期内
        // 不变——无设置页热生效诉求）。
        let prefs_cfg = cfg.browser.clone();
        let manager = BrowserManager::new(
            home.join("browser").join("webchat"),
            Box::new(move || BrowserPrefs {
                kind: prefs_cfg.kind.clone(),
                executable: prefs_cfg.executable.clone(),
            }),
            None,
        );
        Self {
            cfg,
            adapters: map,
            manager,
            rt: tokio::sync::Mutex::new(None),
            login_cache: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn adapter(&self, site_id: &str) -> Option<&AdapterSpec> {
        self.adapters.get(site_id)
    }

    /// 已装载站点 id 清单（字典序）。
    pub fn adapter_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.adapters.keys().cloned().collect();
        v.sort();
        v
    }

    /// 模型名 → (site, variant) 解析（进程内 lane 唯一入口；语义与独立
    /// 网关 assemble 路由表同源）。接受 `webchat/<site>-<variant>` 与裸
    /// `webchat/<site>`（路由到缺省变体：config 显式（须可路由）> 适配器
    /// default > 首个可路由；单变体站点 variant = 空串缺省形态）。
    /// 未知站点 = bad_request（错误文本带可用清单=发现机制）；变体不在册
    /// 或不可路由 = bad_request / action_required（带校准指引）。
    pub fn resolve_site_variant(&self, model: &str) -> Result<(String, String), WebChatError> {
        let rest = crate::openai::variant_of_model(model);
        let (site, variant) = match crate::openai::split_model_id(&format!("webchat/{rest}")) {
            Some((s, v)) => (s, v),
            None => {
                // 裸站点名（或空）：解析缺省变体。
                let spec = self.adapters.get(rest).ok_or_else(|| {
                    WebChatError::bad_request(format!(
                        "未知站点 {rest:?}——可用站点: {:?}（模型名形态 \
                         webchat/<site>-<variant> 或裸 webchat/<site>）",
                        self.adapter_ids()
                    ))
                })?;
                let routable = spec.routable_variants();
                // 单变体站点（空变体表）：裸形态即缺省形态——gateway
                // assemble 同源语义（无可切变体，config 显式缺省不参与）。
                // BUG-20261212-033：旧实现 default_variant_id() 与
                // routable.first() 双 None → 400「无可路由变体」，对
                // list_sites/enable_site 自己广告的裸 model id 报错
                // （独立网关同一形态放行——lane 分歧）。
                let variant = if spec.model_variants.is_empty() {
                    String::new()
                } else {
                    let fb = spec
                        .default_variant_id()
                        .or_else(|| routable.first().cloned())
                        .ok_or_else(|| {
                            WebChatError::bad_request(format!(
                                "站点 {} 无可路由变体（适配器变体校准检查）",
                                spec.site.id
                            ))
                        })?;
                    // config 显式缺省须可路由（gateway assemble 同款校验）。
                    let configured = self
                        .cfg
                        .sites
                        .get(&spec.site.id)
                        .map(|s| s.default_variant.trim().to_string())
                        .filter(|s| !s.is_empty());
                    match configured {
                        Some(cv) => {
                            if !routable.contains(&cv) {
                                return Err(WebChatError::bad_request(format!(
                                    "config sites.{}.default_variant 指向不可路由变体 {cv:?}\
                                     （可路由：{routable:?}）",
                                    spec.site.id
                                )));
                            }
                            cv
                        }
                        None => fb,
                    }
                };
                (spec.site.id.clone(), variant)
            }
        };
        let spec = self.adapters.get(&site).ok_or_else(|| {
            WebChatError::bad_request(format!(
                "未知站点 {site:?}——可用站点: {:?}",
                self.adapter_ids()
            ))
        })?;
        // 显式变体形态：不在册 = bad_request；在册不可路由 = action_required
        // 带原因（单变体站点空表任意名放行——has_variant 空表恒真）。
        if !spec.has_variant(&variant) {
            return Err(WebChatError::bad_request(format!(
                "站点 {} 无变体 {variant:?}——在册: {:?}",
                site,
                spec.variant_ids()
            )));
        }
        if let Some(v) = spec.model_variants.get(&variant)
            && !spec.variant_routable(v)
        {
            return Err(WebChatError::action_required(
                spec.unroutable_reason(&variant)
                    .unwrap_or_else(|| format!("变体 {variant} 不可路由")),
            ));
        }
        Ok((site, variant))
    }

    /// 登录探针（免费 snapshot 求值——不发消息不耗额度）：挑战命中 =
    /// 未登录；输入框在场 = 就绪；其余 = Unknown。2s 结果缓存（前端轮询
    /// 防刷屏）。**只读不拉起**（2026-12-11 用户实测「关窗后检查登录把窗
    /// 口拽回来」根修）：运行态缺席/浏览器已死 = 诚实「未开启」；开窗
    /// 语义收在 `open_site`（enable 路径）与 turn 的 ensure_runtime
    /// ——探针不得有 spawn 副作用。
    pub async fn probe_login(&self, site_id: &str) -> LoginState {
        if !self.adapters.contains_key(site_id) {
            return LoginState::Unknown(format!(
                "站点未装载 {site_id:?}——可用: {:?}",
                self.adapter_ids()
            ));
        }
        {
            let cache = self.login_cache.lock().await;
            if let Some((at, st)) = cache.get(site_id)
                && at.elapsed() < Duration::from_secs(2)
            {
                return st.clone();
            }
        }
        let st = self.probe_login_uncached(site_id).await;
        self.login_cache
            .lock()
            .await
            .insert(site_id.to_string(), (Instant::now(), st.clone()));
        st
    }

    /// 显式开窗开 tab（enable 路径的「按下即开窗登录」；探针与 status
    /// 不经此）。浏览器缺席 = ActionRequired（装浏览器/改配置是人工面）。
    pub async fn open_site(&self, site_id: &str) -> Result<(), WebChatError> {
        let spec = self.adapters.get(site_id).ok_or_else(|| {
            WebChatError::bad_request(format!(
                "未知站点 {site_id:?}——可用: {:?}",
                self.adapter_ids()
            ))
        })?;
        let mut guard = self.ensure_runtime().await?;
        let rt = guard.as_mut().expect("ensure_runtime 成功则运行态必在");
        ensure_tab(rt, spec).await.map(|_| ())
    }

    async fn probe_login_uncached(&self, site_id: &str) -> LoginState {
        // 探针绝不向上抛错：任何失败面落 Unknown（人工可读原因内嵌）。
        let spec = &self.adapters[site_id];
        // 只读纪律：锁被 turn 占用 = 诚实「忙」，不排队不拉起（有界等待
        // 防探针把 status 面拖死）；运行态缺席/浏览器已死 = 诚实「未开启」
        // （拉起是 turn/enable 的语义，探针零副作用）。
        let mut guard = match tokio::time::timeout(Duration::from_secs(2), self.rt.lock()).await {
            Ok(g) => g,
            Err(_) => return LoginState::Unknown("引擎忙（turn 进行中），稍后再查".to_string()),
        };
        let alive = match guard.as_ref() {
            Some(rt) => rt.session.is_alive().await,
            None => false,
        };
        if !alive {
            return LoginState::Unknown("浏览器未开启——发消息时会自动开启".to_string());
        }
        let rt = guard.as_mut().expect("alive 分支运行态必在");
        let target = match ensure_tab(rt, spec).await {
            Ok(t) => t,
            Err(e) => return LoginState::Unknown(format!("站点 tab: {e}")),
        };
        // 复用统一探针（stop 信号不参与登录判定，传空）。
        let probe_js = snapshot_js(&ProbeArgs {
            input: spec.input.selector.0.clone(),
            reply: spec.reply.selector.0.clone(),
            stop: Vec::new(),
            challenge: spec.challenge.selectors.0.clone(),
        });
        let raw = match eval_js(rt, &target, &probe_js).await {
            Ok(r) => r,
            Err(e) => return LoginState::Unknown(format!("页面求值: {e}")),
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
        if !parsed
            .get("challenge")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .is_empty()
        {
            return LoginState::NeedLogin {
                hint: spec.challenge.hint.clone(),
            };
        }
        if parsed
            .get("input")
            .and_then(|i| i.as_bool())
            .unwrap_or(false)
        {
            return LoginState::Ready;
        }
        LoginState::Unknown(
            "输入框未出现且挑战未命中——页面可能仍在加载或站点改版（重试或校准适配器）".to_string(),
        )
    }

    /// 站点清单投影（卡片枚举 = 按钮清单；启用状态读 config 单一真相源）。
    pub fn list_sites(&self) -> Vec<SiteBrief> {
        let mut sites: Vec<SiteBrief> = self
            .adapters
            .values()
            .map(|spec| {
                let routable = spec.routable_variants();
                let fb = spec
                    .default_variant_id()
                    .or_else(|| routable.first().cloned())
                    .unwrap_or_default();
                // 单变体站点（空变体表）：缺省变体投影恒空串——assemble/
                // resolve 同源语义（config 显式缺省对无可切变体的站点不参
                // 与）。BUG-20261212-035（033 横扫补齐）：广告面未收敛，
                // config 手写 default_variant 时 enable_site 会经本投影推
                // 荐变体形态 model id，独立网关对同形态 400。
                // BUG-20261218-004：多变体站点 config 手写 default_variant
                // 指向不可路由变体时，本投影曾盲信照搬——enable_site 经
                // default_model_id 推荐不在 model_ids 里的 id，WSAPI enable
                // 在 upsert 后 set_default 报「model not found」（真因 =
                // config 键指向错误，被误导性报错遮蔽），每次重试同样失败
                // = 确定性死锁，且 config.toml enabled=true 已写盘成半状态。
                // 广告面收敛：不可路由的 config 缺省回落适配器有效缺省
                // （fb ∈ routable——default=true 恒可路由），WARN 点名
                // config 键与路由面（assemble/resolve 拒绝文案）同词表。
                let default_variant = if spec.model_variants.is_empty() {
                    String::new()
                } else {
                    let configured = self.cfg.default_variant(&spec.site.id, &fb);
                    if routable.contains(&configured) {
                        configured
                    } else {
                        let site_id = spec.site.id.as_str();
                        tracing::warn!(
                            "[Webchat] config sites.{site_id}.default_variant 指向不可路由变体 \
                             {configured:?}（可路由：{routable:?}）——广告面回落适配器缺省 {fb:?}"
                        );
                        fb
                    }
                };
                let model_ids = if routable.is_empty() {
                    // 单变体站点：裸形态（gateway assemble 同款）。
                    vec![format!("webchat/{}", spec.site.id)]
                } else {
                    routable
                        .iter()
                        .map(|v| crate::openai::model_id(&spec.site.id, v))
                        .collect()
                };
                SiteBrief {
                    id: spec.site.id.clone(),
                    name: spec.site.name.clone(),
                    enabled: self.cfg.site_enabled(&spec.site.id),
                    url: spec.site.url.clone(),
                    default_variant,
                    routable_variants: routable,
                    model_ids,
                }
            })
            .collect();
        sites.sort_by(|a, b| a.id.cmp(&b.id));
        sites
    }

    /// 启动预检：浏览器可执行文件可解析（缺浏览器/全候选落空 = 启动
    /// loud 失败，不留到首个 turn 深处）。
    pub fn precheck_browser(&self) -> Result<(), String> {
        let (kind, exe) = self.manager.resolve_browser(None, None).map_err(|e| {
            format!("浏览器不可用: {e}（安装 Chrome/Edge 或在 webchat/config.toml [browser] 指定）")
        })?;
        tracing::info!(
            "[webchat] 浏览器预检通过（{} @ {}）",
            kind.display_name(),
            exe.display()
        );
        Ok(())
    }

    /// 单 turn 执行（gateway worker 串行调用；on_delta 收流式增量；
    /// cancelled 每步边界轮询——客户端断开/关停即中止）。泛型约束：F
    /// Send 保证 future 可 tokio::spawn（dyn FnMut 不 Send）。
    #[allow(clippy::too_many_lines)]
    pub async fn run_turn<F: FnMut(&str) + Send, C: Fn() -> bool + Send>(
        &self,
        site_id: &str,
        variant: &str,
        prompt: &str,
        on_delta: &mut F,
        cancelled: &C,
    ) -> Result<TurnOutput, WebChatError> {
        let spec = self
            .adapters
            .get(site_id)
            .ok_or_else(|| WebChatError::bad_request(format!("未知站点: {site_id}")))?;
        // 可路由性再核（防御：装配路由表与适配器现值之间的窗口期）。
        if let Some(v) = spec.model_variants.get(variant)
            && !spec.variant_routable(v)
        {
            return Err(WebChatError::action_required(
                spec.unroutable_reason(variant).unwrap_or_else(|| {
                    format!("变体 {variant} 不可路由（无 toggle 且未声明 default）")
                }),
            ));
        }
        if cancelled() {
            return Err(WebChatError::cancelled());
        }

        let mut guard = self.ensure_runtime().await?;
        let rt = guard.as_mut().expect("ensure_runtime 成功则运行态必在");

        // ① per-site tab（缓存 target 已死/缺席 → createTarget）。
        let target = ensure_tab(rt, spec).await?;
        rt.session
            .set_working_tab(&target)
            .await
            .map_err(|e| WebChatError::upstream(format!("点名工作 tab: {e}")))?;
        ensure_attach(rt, &target).await?;
        if cancelled() {
            return Err(WebChatError::cancelled());
        }

        // ② 新会话形态：按钮优先，点击失败回落导航；只有 navigate_url 直接
        // 导航（SPA 回根路由 = 新会话通用兜底）。
        if let Some(btn) = &spec.new_chat.button {
            let clicked = click_first_hit(rt.session.clone(), &btn.0).await;
            if let Err(reason) = clicked {
                tracing::warn!("[webchat] 新对话按钮点击失败（{reason}），回落导航");
                navigate_new_chat(rt, spec).await?;
            }
        } else {
            navigate_new_chat(rt, spec).await?;
        }

        // ③ 统一探针 JS（构造一次，后续就绪/注入校验/发送确认/完成等待共
        // 用同一契约）。
        let probe_js = snapshot_js(&ProbeArgs {
            input: spec.input.selector.0.clone(),
            reply: spec.reply.selector.0.clone(),
            stop: spec
                .completion
                .stop_button
                .as_ref()
                .map(|s| s.0.clone())
                .unwrap_or_default(),
            challenge: spec.challenge.selectors.0.clone(),
        });

        // ④ 就绪等待：输入框在场且无挑战。挑战连续两次命中 = 实（防瞬时
        // 误报）→ 403 人工动作面（重试只烧配额，登录/过验证才是出路）。
        let ready_deadline = Instant::now() + Duration::from_millis(self.cfg.turn.ready_timeout_ms);
        let mut challenge_hits = 0u32;
        let mut input_ready = false;
        let mut page_url = String::new();
        let mut ready_eval_fails = 0u32;
        while Instant::now() < ready_deadline {
            if cancelled() {
                return Err(WebChatError::cancelled());
            }
            match eval_js(rt, &target, &probe_js).await {
                Ok(raw) => {
                    ready_eval_fails = 0;
                    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                    page_url = parsed
                        .get("url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .to_string();
                    let challenge = parsed
                        .get("challenge")
                        .and_then(|c| c.as_str())
                        .unwrap_or("");
                    if !challenge.is_empty() {
                        challenge_hits += 1;
                        if challenge_hits >= 2 {
                            return Err(WebChatError::action_required(format!(
                                "{}（命中 {challenge}，页面 {page_url}）",
                                spec.challenge.hint
                            )));
                        }
                    } else {
                        challenge_hits = 0;
                        if parsed
                            .get("input")
                            .and_then(|i| i.as_bool())
                            .unwrap_or(false)
                        {
                            input_ready = true;
                            break;
                        }
                    }
                }
                Err(e) => {
                    ready_eval_fails += 1;
                    if ready_eval_fails >= EVAL_FAIL_TOLERANCE {
                        return Err(e);
                    }
                }
            }
            tokio::time::sleep(READY_POLL).await;
        }
        if !input_ready {
            return Err(WebChatError::action_required(format!(
                "页面就绪超时（{}ms）：输入框未出现（候选 {:?}，页面 {page_url}）——站点可能改版或未登录，需校准适配器或人工登录",
                self.cfg.turn.ready_timeout_ms, spec.input.selector.0
            )));
        }
        if cancelled() {
            return Err(WebChatError::cancelled());
        }

        // ⑤ 变体切换（有 toggle 才动；default 形态无需切换）。
        if let Some(v) = spec.model_variants.get(variant)
            && let Some(tgl) = &v.toggle
        {
            click_first_hit(rt.session.clone(), &tgl.0)
                .await
                .map_err(|reason| {
                    WebChatError::upstream(format!(
                        "变体 {variant} 切换钮未命中: {reason}——站点可能改版，需校准适配器"
                    ))
                })?;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        // ⑥ 输入注入（native setter + input/change 事件；文本走 base64 由
        // 页面 atob 解码，免 JS 字符串转义面）+ 生效校验（inputLen>0）。
        let set = eval_js(
            rt,
            &target,
            &set_input_js(&spec.input.selector.0, &b64_encode(prompt)),
        )
        .await?;
        if set != "true" {
            return Err(WebChatError::action_required(format!(
                "输入框未找到（候选 {:?}）：站点可能改版，需校准适配器",
                spec.input.selector.0
            )));
        }
        {
            let raw = eval_js(rt, &target, &probe_js).await?;
            let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            let input_len = parsed
                .get("inputLen")
                .and_then(|l| l.as_i64())
                .unwrap_or(-1);
            if input_len <= 0 {
                return Err(WebChatError::action_required(format!(
                    "输入注入未生效（inputLen={input_len}）：站点输入框可能拒绝程序化写入，需校准适配器"
                )));
            }
        }

        // ⑦ 发送前 mark：在场回复节点盖 seen 戳 + 写回显基线（prompt 规范
        // 化文本）——防「把自己的 prompt/用户气泡当答案」。
        let _ = eval_js(
            rt,
            &target,
            &mark_js(&spec.reply.selector.0, &b64_encode(prompt)),
        )
        .await?;
        if cancelled() {
            return Err(WebChatError::cancelled());
        }

        // ⑧ 发送：按钮优先；按钮缺失/失败且 enter_to_send 时 trusted Enter
        // （driver Key 带 selector 先 el.focus() 承接焦点）。
        let mut used_button = false;
        if let Some(btn) = &spec.send.button {
            match click_first_hit(rt.session.clone(), &btn.0).await {
                Ok(()) => used_button = true,
                Err(reason) if !spec.send.enter_to_send => {
                    return Err(WebChatError::action_required(format!(
                        "发送钮点击失败: {reason}：站点可能改版，需校准适配器"
                    )));
                }
                Err(_) => tracing::warn!("[webchat] 发送钮点击失败，回落 Enter 发送"),
            }
        }
        if !used_button {
            key_enter_first_hit(rt, &spec.input.selector.0)
                .await
                .map_err(|reason| WebChatError::upstream(format!("Enter 发送失败: {reason}")))?;
        }
        let send_at = Instant::now();

        // ⑨ 发送生效确认：生成信号 / 输入清空 / 新回复节点任一出现 = 已发
        // （点「ok」≠ 已发——输入框没清、气泡没起都是假发送）。按钮路径
        // 失败且允许 Enter 时补一发（**只补一次**：第二发有双发风险）。
        if !send_effect_confirmed(rt, &target, &probe_js).await {
            if used_button && spec.send.enter_to_send {
                tracing::warn!("[webchat] 发送钮后未见生成信号，补一发 Enter");
                key_enter_first_hit(rt, &spec.input.selector.0)
                    .await
                    .map_err(|reason| {
                        WebChatError::upstream(format!("Enter 补发失败: {reason}"))
                    })?;
            }
            if !send_effect_confirmed(rt, &target, &probe_js).await {
                return Err(WebChatError::action_required(format!(
                    "发送未生效（{}ms 内无生成信号、输入未清空、无新回复节点）——请检查浏览器窗口人工确认；重试只会重复发送",
                    SEND_VERIFY_WINDOW.as_millis()
                )));
            }
        }
        if cancelled() {
            stop_best_effort(rt, spec).await;
            return Err(WebChatError::cancelled());
        }

        // ⑩ 完成等待 + 增量投递：poll 全文快照是单一真相（收尾以最后一次
        // 全量快照为准），增量经 Emitter 稳定窗 + 标记守卫裁剪。
        let has_stop = spec.completion.stop_button.is_some();
        let quiet_ms = spec.quiet_ms_for(variant, self.cfg.turn.quiet_ms);
        let mut state = CompletionState::new(
            quiet_ms,
            self.cfg.turn.first_token_ms,
            self.cfg.turn.max_turn_ms,
            has_stop,
        );
        let mut emitter = Emitter::new(self.cfg.turn.stable_ms);
        let mut last_text = String::new();
        let mut last_change = send_at;
        let mut eval_fail_streak = 0u32;
        let poll = Duration::from_millis(self.cfg.turn.poll_interval_ms.max(100));
        loop {
            tokio::time::sleep(poll).await;
            if cancelled() {
                stop_best_effort(rt, spec).await;
                return Err(WebChatError::cancelled());
            }
            let raw = match eval_js(rt, &target, &probe_js).await {
                Ok(v) => {
                    eval_fail_streak = 0;
                    v
                }
                Err(e) => {
                    eval_fail_streak += 1;
                    if eval_fail_streak >= EVAL_FAIL_TOLERANCE {
                        tracing::error!(
                            "[webchat] 页面求值连续 {eval_fail_streak} 次失败，熔断停车"
                        );
                        return Err(e);
                    }
                    continue;
                }
            };
            let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            let text = parsed
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            let generating = parsed
                .get("generating")
                .and_then(|g| g.as_bool())
                .unwrap_or(false);
            let changed = text != last_text;
            if changed {
                last_change = Instant::now();
                last_text = text.clone();
            }
            state.ms_since_send = send_at.elapsed().as_millis() as u64;
            state.ms_since_change = last_change.elapsed().as_millis() as u64;
            let snap = Snapshot {
                generating,
                text: last_text.clone(),
            };
            let now_ms = send_at.elapsed().as_millis() as u64;
            match state.observe_changed(&snap, changed) {
                Verdict::Continue => {
                    deliver(on_delta, emitter.tick(now_ms, &text));
                }
                Verdict::Done => {
                    deliver(on_delta, emitter.finish(&text));
                    return Ok(TurnOutput {
                        content: last_text,
                        interrupted: false,
                        rewritten: emitter.rewritten(),
                    });
                }
                Verdict::FirstTokenTimeout => {
                    return Err(WebChatError::action_required(format!(
                        "发送后 {}ms 无任何输出：可能发送失败或站点改版（回复选择器 {:?} 校准检查）——请检查浏览器窗口人工确认",
                        self.cfg.turn.first_token_ms, spec.reply.selector.0
                    )));
                }
                Verdict::WallClockTimeout => {
                    tracing::warn!(
                        "[webchat] turn 墙钟到顶（{}ms），带部分输出（{} chars）诚实停车",
                        self.cfg.turn.max_turn_ms,
                        last_text.chars().count()
                    );
                    deliver(on_delta, emitter.finish(&text));
                    return Ok(TurnOutput {
                        content: last_text,
                        interrupted: true,
                        rewritten: emitter.rewritten(),
                    });
                }
            }
        }
    }
}

/// Tick → on_delta（流式投递单点；空串不投）。
fn deliver(on_delta: &mut impl FnMut(&str), tick: Tick) {
    match tick {
        Tick::None => {}
        Tick::Append(s) | Tick::Rewrite(s) => {
            if !s.is_empty() {
                on_delta(&s);
            }
        }
    }
}

/// 发送生效确认窗口：生成信号 / 输入清空 / 新回复节点任一出现 = 已发。
async fn send_effect_confirmed(rt: &mut Runtime, target: &str, probe_js: &str) -> bool {
    let deadline = Instant::now() + SEND_VERIFY_WINDOW;
    let mut eval_fails = 0u32;
    while Instant::now() < deadline {
        tokio::time::sleep(SEND_VERIFY_POLL).await;
        match eval_js(rt, target, probe_js).await {
            Ok(raw) => {
                eval_fails = 0;
                let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                let generating = parsed
                    .get("generating")
                    .and_then(|g| g.as_bool())
                    .unwrap_or(false);
                let input_len = parsed
                    .get("inputLen")
                    .and_then(|l| l.as_i64())
                    .unwrap_or(-1);
                let node_count = parsed
                    .get("nodeCount")
                    .and_then(|c| c.as_u64())
                    .unwrap_or(0);
                let text = parsed
                    .get("text")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .trim()
                    .is_empty();
                if generating || input_len == 0 || node_count > 0 || !text {
                    return true;
                }
            }
            Err(_) => {
                eval_fails += 1;
                if eval_fails >= EVAL_FAIL_TOLERANCE {
                    return false;
                }
            }
        }
    }
    false
}

/// SelectorList 候选契约的 act 消费单点（BUG-20270101-017：按序候选逐个
/// 试，首个 act 成功的用——与 JS 求值路径候选遍历语义同源；driver 对未
/// 命中选择器返回 Err 且零副作用（click/key 焦点承接均在键派发或点击派
/// 发之前），逐候选迭代无重放风险）。全败 Err 携带完整候选清单 + 末次
/// 失败原因（错误现场自带「试过哪些」，不只首候选）。
async fn act_first_hit<F, Fut>(selectors: &[String], mut act: F) -> Result<(), String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let mut last_err = String::new();
    for sel in selectors {
        match act(sel.clone()).await {
            Ok(()) => return Ok(()),
            Err(e) => last_err = e,
        }
    }
    Err(format!("候选 {selectors:?} 全部未命中: {last_err}"))
}

/// Click 面候选迭代（[`act_first_hit`] 的 Click 特化，收敛各调用点样板）。
async fn click_first_hit(session: Arc<BrowserSession>, selectors: &[String]) -> Result<(), String> {
    act_first_hit(selectors, |sel| {
        let session = session.clone();
        async move {
            session
                .act(
                    &WebAction::Click {
                        selector: Some(sel),
                        x: None,
                        y: None,
                    },
                    None,
                )
                .await
                .map(|_| ())
        }
    })
    .await
}

/// Enter 发送候选迭代：输入框逐候选 focus+派发（首个成功即用）——输入
/// 注入(JS)命中的候选与 Enter 焦点承接候选可能不同位，首候选缺席时不再
/// 硬死（BUG-20270101-017 同族位点）。
async fn key_enter_first_hit(rt: &Runtime, input_selectors: &[String]) -> Result<(), String> {
    let session = rt.session.clone();
    act_first_hit(input_selectors, |sel| {
        let session = session.clone();
        async move {
            session
                .act(
                    &WebAction::Key {
                        key: "Enter".to_string(),
                        phase: KeyPhase::Press,
                        hold_ms: None,
                        selector: Some(sel),
                    },
                    None,
                )
                .await
                .map(|_| ())
        }
    })
    .await
}

/// 取消时尽力点一次停止钮（防站点继续烧配额）；失败静默（取消路径不追
/// 加错误面）。
async fn stop_best_effort(rt: &Runtime, spec: &AdapterSpec) {
    let Some(stop) = &spec.completion.stop_button else {
        return;
    };
    let _ = click_first_hit(rt.session.clone(), &stop.0).await;
}

/// 浏览器会话 + CDP 连接就绪（死了重 spawn；孤儿收养由 session.spawn
/// 自带——gateway 重启不重复开窗）。返回锁 guard：调用方持 guard 整个
/// turn 独占运行态。
async fn ensure_runtime_locked(
    engine: &Engine,
) -> Result<tokio::sync::MutexGuard<'_, Option<Runtime>>, WebChatError> {
    let mut guard = engine.rt.lock().await;
    if let Some(rt) = guard.as_ref() {
        if rt.session.is_alive().await {
            return Ok(guard);
        }
        tracing::warn!("[webchat] 浏览器会话已死，重新 spawn");
    }
    let kind = engine.cfg.browser.kind.trim();
    let kind_override = if kind.is_empty() || kind == "auto" {
        None
    } else {
        Some(kind.to_string())
    };
    let exe = engine.cfg.browser.executable.trim();
    let exe_override = if exe.is_empty() {
        None
    } else {
        Some(exe.to_string())
    };
    let session = engine
        .manager
        .spawn(
            kind_override.as_deref(),
            exe_override.as_deref(),
            Some("webchat"),
        )
        .await
        .map_err(|e| {
            // 浏览器缺席是人工动作面（装浏览器/改配置），403 终态不重试
            //——502 重试只会反复开进程失败。
            WebChatError::action_required(format!(
                "浏览器不可用: {e}——安装 Chrome/Edge，或在 webchat/config.toml [browser] 配置 kind/executable"
            ))
        })?;
    let (port, ws_path) = cdp::read_devtools_active_port(&session.profile_dir)
        .ok_or_else(|| WebChatError::internal("DevToolsActivePort 缺失（spawn 后必在）"))?;
    let conn = CdpConn::connect(port, &ws_path)
        .await
        .map_err(|e| WebChatError::upstream(format!("CDP 连接失败: {e}")))?;
    *guard = Some(Runtime {
        session,
        conn,
        site_tabs: HashMap::new(),
        attach: HashMap::new(),
    });
    tracing::info!("[webchat] 浏览器会话就绪（CDP port {port}）");
    Ok(guard)
}

impl Engine {
    /// 运行态获取（self 方法形态；free fn 会借 self.rt 跨 await，收在
    /// impl 里保持调用点整洁）。
    async fn ensure_runtime(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, Option<Runtime>>, WebChatError> {
        ensure_runtime_locked(self).await
    }
}

/// 新会话 = 导航（SPA 回根路由）。
async fn navigate_new_chat(rt: &mut Runtime, spec: &AdapterSpec) -> Result<(), WebChatError> {
    let url = spec
        .new_chat
        .navigate_url
        .clone()
        .unwrap_or_else(|| spec.site.url.clone());
    rt.session
        .act(
            &WebAction::Navigate {
                url,
                timeout_ms: None,
            },
            None,
        )
        .await
        .map(|_| ())
        .map_err(|e| WebChatError::upstream(format!("导航到 {}: {e}", spec.site.url)))
}

/// 站点 tab 就绪（缓存 target 已死/缺席 → createTarget）。
async fn ensure_tab(rt: &mut Runtime, spec: &AdapterSpec) -> Result<String, WebChatError> {
    let live = rt
        .conn
        .call("Target.getTargets", json!({}), Duration::from_secs(5))
        .await
        .map_err(|e| WebChatError::upstream(format!("Target.getTargets: {e}")))?;
    let alive = |tid: &str| -> bool {
        live.get("targetInfos")
            .and_then(|t| t.as_array())
            .map(|arr| {
                arr.iter().any(|t| {
                    t.get("targetId").and_then(|i| i.as_str()) == Some(tid)
                        && t.get("type").and_then(|x| x.as_str()) == Some("page")
                })
            })
            .unwrap_or(false)
    };
    if let Some(tid) = rt.site_tabs.get(&spec.site.id) {
        if alive(tid) {
            return Ok(tid.clone());
        }
        tracing::warn!("[webchat] 站点 {} tab 已死，重建", spec.site.id);
        rt.attach.remove(tid);
    }
    let created = rt
        .conn
        .call(
            "Target.createTarget",
            json!({ "url": spec.site.url }),
            Duration::from_secs(15),
        )
        .await
        .map_err(|e| WebChatError::upstream(format!("开站点 tab: {e}")))?;
    let tid = created
        .get("targetId")
        .and_then(|t| t.as_str())
        .ok_or_else(|| WebChatError::internal("Target.createTarget 无 targetId"))?
        .to_string();
    rt.site_tabs.insert(spec.site.id.clone(), tid.clone());
    tracing::info!("[webchat] 站点 {} tab 就绪（target {tid}）", spec.site.id);
    Ok(tid)
}

/// flatten attach 会话就绪（stale 由 eval_js 的重试臂处理）。
async fn ensure_attach(rt: &mut Runtime, target: &str) -> Result<String, WebChatError> {
    attach(rt, target).await
}

/// flatten attach（缓存命中直返；缺席重挂）。
async fn attach(rt: &mut Runtime, target: &str) -> Result<String, WebChatError> {
    if let Some(sid) = rt.attach.get(target) {
        return Ok(sid.clone());
    }
    let attached = rt
        .conn
        .call(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            Duration::from_secs(5),
        )
        .await
        .map_err(|e| WebChatError::upstream(format!("attach target: {e}")))?;
    let sid = attached
        .get("sessionId")
        .and_then(|s| s.as_str())
        .ok_or_else(|| WebChatError::internal("attach 无 sessionId"))?
        .to_string();
    rt.attach.insert(target.to_string(), sid.clone());
    Ok(sid)
}

/// flatten 子会话 evaluate（returnByValue；stale 一次重挂重试——导航换
/// 渲染进程后 flatten session 可能失效，重挂即愈）。
async fn eval_js(rt: &mut Runtime, target: &str, expression: &str) -> Result<String, WebChatError> {
    let sid = attach(rt, target).await?;
    let expr = expression.to_string();
    match eval_via(rt, &sid, &expr).await {
        Ok(v) => Ok(v),
        Err(first) => {
            tracing::warn!("[webchat] evaluate 失败（{first}），重挂 attach 重试");
            rt.attach.remove(target);
            let sid = attach(rt, target).await?;
            eval_via(rt, &sid, &expr).await
        }
    }
}

/// CDP 求值失败的错误分类（单一真相源）。BUG-20261218-003：此前 inline
/// `WebChatError::internal`（500 api_error）违背 error.rs 分类学——「求值
/// 异常」明列 502 Upstream 族（CDP/导航/求值、tab 丢失）。后果：进程内
/// provider 的 Upstream→Unknown 不可重试特例（map_err 非幂等 turn 防重复
/// 发送根修，2026-12-11）罩不住 Internal 类——后发送期求值熔断（3 连败
/// 熔断在 send 生效确认之后）落 500 Overloaded 可重试 → agent loop 重试 =
/// 重跑注入+发送，站点重复发送，正是该根修要消灭的危害。收在命名构造点
/// 供回归钉。
fn eval_failure(e: impl std::fmt::Display) -> WebChatError {
    WebChatError::upstream(format!("evaluate: {e}"))
}

async fn eval_via(rt: &Runtime, sid: &str, expression: &str) -> Result<String, WebChatError> {
    let res = rt
        .conn
        .call_in_session(
            Some(sid),
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
            Duration::from_secs(10),
        )
        .await
        .map_err(eval_failure)?;
    parse_eval_outcome(&res)
}

/// CDP evaluate 响应 → 结果串（单一解析点）。BUG-20261220-006：页面 JS
/// 异常（exceptionDetails 在场）此前只打 debug 日志吞成 Ok("")——探针
/// 全空快照把 JS 故障伪装成「首字超窗/输入框未出现/输入注入未生效」403
/// 误诊，且完成等待期已投递内容被空快照清零（last_text="" 覆写 + 假
/// REWRITE_NOTE + 墙钟终局空 content）。家族纪律：nemesis-browser
/// driver::eval_result_value 与 nemesis-guest browser 同款——求值异常 =
/// 驱动类失败，走 eval_failure（502 Upstream）进 eval_fail_streak 熔断
///（BUG-20261218-003 只收口了传输失败臂，异常臂同族补齐）。
fn parse_eval_outcome(res: &Value) -> Result<String, WebChatError> {
    if let Some(exc) = res.pointer("/exceptionDetails").filter(|v| !v.is_null()) {
        let msg = exc
            .pointer("/exception/description")
            .and_then(|d| d.as_str())
            .or_else(|| {
                exc.pointer("/exception/details/0/text")
                    .and_then(|t| t.as_str())
            })
            .or_else(|| exc.get("text").and_then(|t| t.as_str()))
            .unwrap_or("未知异常");
        tracing::debug!("[webchat] 页面 JS 异常: {msg}");
        return Err(eval_failure(format!("页面 JS 异常: {msg}")));
    }
    Ok(res
        .pointer("/result/value")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

#[cfg(test)]
mod tests;
