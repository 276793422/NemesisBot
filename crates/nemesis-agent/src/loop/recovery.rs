//! LLM 调用恢复环（器官 4 自 `loop/run_loop.rs` 物理搬迁；docs/PLAN/
//! 2026-09-23_.md /4a-4e）。
//! 语义零变化：首呼 select 超时包装、context 压缩环（4a）、429 预算环（4b）、
//! transient 退避环（4c）、LLM post-hooks 受守卫重呼（4d）；四处 tool_defs
//! 重建（4a/4b/4c/ 凭据卡重试）统一走 [`AgentLoop::effective_tool_defs`]——
//! 与主调用同源同闸（根修：此前走 rebuild_full_tool_defs
//! 全量无闸重建，恢复重试请求绕过 tier/hidden/plan/connector 供给闸，且
//! 过滤激活场景 prompt cache 前缀断裂）。
//!
//! 器官出口约定（对照表）：原 `events.push(..) + break/ break 'turn`
//! 的六个终局出口统一改为 `Err(终局事件)` 返回，骨架（run_llm_loop）统一
//! `push + break`——事件向量与文案逐字节不变，golden transcript 把关。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// 流中断 partial 分隔符与 tool_calls 截断标记。
///
/// ⚠ 分层约束：`nemesis-providers` 只是 agent 的 dev-dependency（生产依赖
/// 图不含），跨层通道只有 Display 文本——本常量为**字面量副本**，与
/// providers 侧 `failover::STREAM_PARTIAL_SEPARATOR` /
/// `STREAM_TOOL_CALLS_TRUNCATED_MARK` 同文互锚（providers 侧测试钉
/// 「Display contains 常量」，本 crate 测试钉字面量值——任一端改文本两端
/// 测试必红）。提取只对头行（首个 `\n` 前）做标记判定，模型任意输出
/// （partial 全文在尾段）污染不了判定。
pub(crate) const STREAM_PARTIAL_SEPARATOR: &str = "\n\n--- 以下为中断前已生成的部分内容 ---\n";
pub(crate) const STREAM_TOOL_CALLS_TRUNCATED_MARK: &str = "，工具调用已截断（不可拼接续写）";

/// cancel/estop 打断终局与 sink 补帧文案单一真相源（BUG-20261107-026）。
/// 打断面共七处 select/检查点（首呼、凭据卡重试、hook 重呼、三恢复环的
/// 环顶/sleep/调用），文案必须逐字节一致——此前三处内联副本（wait_
/// estop_engaged 同款防漂移抽取先例），恢复环接入后位点更多，收拢成常量。
pub(crate) const CANCEL_DONE_MSG: &str = "已取消";
pub(crate) const CANCEL_SINK_MSG: &str = "已取消（用户中断）";
/// 急停终局文案的公共前缀：三种措辞（本模块「LLM 调用已中断」/
/// run_loop 轮顶「已停止当前任务」/ tool_batch 批内「工具调用已拒绝」）
/// 共用。续跑搁置合成按它识别急停文案选澄清行
/// （`run_loop::interrupt_clarifier`）。
pub(crate) const ESTOP_DONE_PREFIX: &str = "⛔ 已急停 (E-STOP)";
pub(crate) const ESTOP_DONE_MSG: &str =
    "⛔ 已急停 (E-STOP) — LLM 调用已中断。发送 `nemesisbot estop --release` 恢复。";
pub(crate) const ESTOP_SINK_MSG: &str = "已急停（E-STOP），LLM 调用已中断";
/// LLM 钩子否决终局文案的公共前缀：pre-hook 拒呼（run_loop
/// build_round_messages）与 post-hook 终止（本模块）两处构造共用——两处
/// 文案后半句不同，前缀逐字节一致（续跑搁置合成的 drift 锁按它识别）。
pub(crate) const HOOK_BLOCK_DONE_PREFIX: &str = "⛔ HOOK BLOCKED [layer:hook|policy:llm_hook] ";

/// 流中断 partial 提取纯函数。
///
/// 从错误串解析 partial 与 tool_calls 截断标记：
/// - 前缀锚 `stream interrupted from provider` 不命中 → `None`（非流中断）；
/// - 分隔符不命中 → `None`（Display 契约破坏，保守不续写）；
/// - 头行含 tool_calls 截断标记 → `has_tool_calls=true`（半截工具调用
///   不可当纯文本续用—— 纪律，调用方不拼接只重试）；
/// - partial 全空白 → `None`（零产出无可续，等同「重试从头」旧行为）。
pub(crate) fn extract_stream_partial(err: &str) -> Option<StreamPartial> {
    if !err.starts_with("stream interrupted from provider") {
        return None;
    }
    let (head, partial) = err.split_once(STREAM_PARTIAL_SEPARATOR)?;
    let has_tool_calls = head.contains(STREAM_TOOL_CALLS_TRUNCATED_MARK);
    if partial.trim().is_empty() {
        return None;
    }
    Some(StreamPartial {
        content: partial.to_string(),
        has_tool_calls,
    })
}

/// 提取产物（[`extract_stream_partial`]）。
pub(crate) struct StreamPartial {
    pub(crate) content: String,
    pub(crate) has_tool_calls: bool,
}

/// 流中断错误形态判定（头行前缀锚 + 黑名单架构前缀，2026-11-24 C1）。
///
/// 两个消费时机各调一次，**锚的语义主体不同**：
/// - 首呼分类（`err` 小写）：选恢复环——首错定环；
/// - 终局臂（`last_err` 小写）：S16 账本行 / history 瘦身 / connect-error
///   用户文案豁免的语义主体都是**末错**——恢复环内错误类别可切换（首错
///   timeout、重试途中撞流中断等混合序列），首错旗标在终局失真会把
///   partial 全文放进 history 并漏 S16 账本行（BUG-20261205-066）。
///
/// 黑名单架构前缀：流内失败事件未收录文案/无 message →
/// "stream failure (model X):" 前缀化 Unknown（failover 侧翻转）。Display
/// 前段是 "unknown error from provider X: " → contains 锚定自产前缀。
/// 排除语义同门：这类错误的尾段同样可能携带上游原文/JSON excerpt 数字
/// （如 "remaining":429），不得误入 context/限流环。
pub(crate) fn is_stream_interrupted_error(err_lower: &str) -> bool {
    err_lower.starts_with("stream interrupted from provider")
        || err_lower.contains("stream failure (model ")
}

/// 网络不可达形态识别（纯函数，退避资格补充判据）。
///
/// 背景（2026-11-03 BUG：退避闸误伤网络不可达）：退避资格此前纯按失败耗时
/// 判（<1s = 上游立即拒绝不退避）——网络不可达（网卡禁用/路由缺失/VPN 断开，
/// Windows `os error 10051` 等）通常 **11ms 内**失败，被误归「立即拒绝」，
/// 3 次瞬发烧完后终局裸报错。实际上网络不可达属「真网络等待」类瞬态：
/// 网卡恢复/VPN 重连通常在秒级窗口内见效，退避重试有效。
///
/// 锚点选取（语言无关）：Windows io::Error 的 FormatMessage 文案随系统语言
/// 本地化，`os error NNNNN` 数字形态是唯一语言无关锚；类 Unix errno 文案
/// （英文小写）作补充。匹配对整个错误链 lowercase 后 contains——传输层
/// 盖章错误（"connect error (model …): …"）的根因链保留原始 os error。
///
/// 刻意排除：connection refused（os error 10061/111）与 DNS 解析失败——
/// 对端明确拒绝/名字解析不了，等待解决不了（门已关上），维持 <1s 不退避
/// 语义；CI 实调护栏（mock 立即失败链零退避不膨胀墙钟）也依赖此语义。
pub(crate) fn is_unreachable_error_shape(err: &str) -> bool {
    let lower = err.to_lowercase();
    [
        // Windows socket 错误码（数字锚，语言无关）：
        "os error 10051", // WSAENETUNREACH 网络不可达
        "os error 10065", // WSAEHOSTUNREACH 主机不可达
        "os error 10060", // WSAETIMEDOUT 连接超时（快路径兜底）
        // reqwest 连接阶段超时盖章标记（BUG-20261231-004）：reqwest 超时
        // 错误不带 os error 文案，transport_error 的 is_connect 臂打此
        // 稳定标记——黑洞/防火墙丢 SYN 的实机形态靠它进本表。
        "connect timeout",
        // 类 Unix errno 文案：
        "network is unreachable", // ENETUNREACH（Linux 常见文案）
        "network unreachable",    // ENETUNREACH（其他平台变体）
        "host unreachable",       // EHOSTUNREACH
        "no route to host",       // EHOSTUNREACH（macOS/部分发行版文案）
        "network is down",        // ENETDOWN
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

impl AgentLoop {
    /// 器官 4：首呼（cancel/estop 可打断 + 超时包装）→ 失败分类进三恢复环 →
    /// post-hooks 终裁。`Ok` = 本轮响应；`Err` = 终局事件（含「已取消」/
    /// E-STOP / 恢复环耗尽 Error / post-hook Block），由骨架 push 后结束本
    /// turn——与原控制流逐出口等价。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_llm_with_recovery(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
        messages: Vec<LlmMessage>,
        tool_defs: Vec<crate::types::ToolDefinition>,
        active_model: &str,
        cancel_token: &tokio_util::sync::CancellationToken,
        voice_playback: bool,
        request_had_images: bool,
        round_start: std::time::Instant,
        st: &TurnState,
    ) -> Result<LlmResponse, AgentEvent> {
        let turns_used = st.turns_used;
        let chat_opts = &st.chat_opts;
        // 会话错误记录（v1 纯追加旁路，docs/REPORT/2026-11-25_会话错误
        // 记录框架交付报告）：首呼请求快照（图片引用降维 A 方案）——
        // recording 关 = None 零成本旁路（连 clone 都不做）。estop/取消
        // 路径在下方 select 臂直接返回，不经任何记录点（estop 全局豁免）。
        let se_snapshot = super::session_error_recorder::snapshot_if_enabled(
            active_model,
            &messages,
            &tool_defs,
            chat_opts,
        );
        // Clone provider Arc so RwLock guard is dropped before.await.
        // Detached 模型覆盖（BUG `board.plan.model` dead-key 修复）：
        // 本回合带覆盖时走覆盖 provider（调用侧解析注入），否则 loop 主
        // provider—— 流式包装对两者同构（包任意 Arc<dyn LlmProvider>）。
        let active_provider_base = instance
            .detached_model_provider()
            .unwrap_or_else(|| self.provider.read().clone());
        // 流式观测 lane——包装后本函数五个调用点（首捕 +
        // 四重试环）共享同一包装实例；重试 = 新流（seq 从 0 重开 + start 帧
        // 重置前端缓冲）。双闸不满足（event tx 未接线 / provider_stream_
        // events 关）→ None → 原 provider 原字节路径，零额外开销。
        // sink 引用另外持一份：cancel/estop 臂 select! 直接 drop chat future
        //（包装器的 Err 臂没机会跑），此处显式补 error 帧让前端流半开收口；
        // 上游超时（chat_call_bounded 内部 drop）无同步钩子，靠重试新流的
        // start 帧重置 + 终答回复覆盖收口（观测 lane 已知边界，模块头注记）。
        let stream_sink = self.provider_stream_sink(context, active_model);
        let active_provider: Arc<dyn LlmProvider> = match &stream_sink {
            Some(sink) => Arc::new(StreamingLlmProvider::new(
                active_provider_base,
                sink.clone(),
            )),
            None => active_provider_base,
        };

        // 订阅急停状态——LLM 调用进行中若触发急停，能即时打断：select 命中
        // estop arm 后，chat future 被 drop → reqwest 取消在途 HTTP 请求。
        // `None`（未接线）时该 arm 永不 resolve（pending），等价于没这条 arm。
        // 注意：subscribe() 返回的是 owned Receiver（不借用 guard），所以这里
        // 拿完就能放掉 estop 的读锁。
        let mut estop_rx = self.security.subscribe();
        // Use tokio::select! to allow cancellation / e-stop during the LLM call.
        // P3B 撞墙检测起点：首次调用的失败时长供 transient 重试链比对。
        let first_call_start = std::time::Instant::now();
        // ②A：首捕同样包超时——挂死连接不再无限等（cancel/estop 臂
        // 仍然可打断超时等待，语义只增不减）。
        // BUG-20261208-074：按本轮实效模型解析外层超时，保证 detached 覆盖模型超时阶梯成立。
        let first_call_timeout =
            self.current_provider_call_timeout_secs_override(Some(active_model));
        let chat_result = tokio::select! {
            result = self.chat_call_escalating(
                first_call_timeout,
                &active_provider,
                active_model,
                messages,
                Some(chat_opts.clone()),
                tool_defs,
                &context.session_key,
            ) => result,
            _ = cancel_token.cancelled() => {
                info!("[AgentLoop] LLM call cancelled while waiting for response, turns_used={}", turns_used);
                if let Some(sink) = &stream_sink {
                    sink.error(CANCEL_SINK_MSG);
                }
                return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
            }
            // 急停：watch 翻成 engaged 才 resolve。（起该等待逻辑抽成
            // wait_estop_engaged 共享——hook 重呼路径用同一段，防漂移。）
            _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                info!(
                    "[AgentLoop] E-stop engaged during LLM call, turns_used={}",
                    turns_used
                );
                if let Some(sink) = &stream_sink {
                    sink.error(ESTOP_SINK_MSG);
                }
                return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
            }
        };

        let response = match chat_result {
            Ok(resp) => resp,
            Err(err) => {
                // 首次调用从发起到失败的时长（Err 臂入口即失败点）。
                let first_call_failed_after = first_call_start.elapsed();
                let err_lower = err.to_lowercase();

                // 会话错误记录（v1 纯追加）：episode 发生行——分类/分派
                // 之前记录四元组（事件=分类+子形态+原文 / sid / 首呼完整
                // 请求快照 / 应答=上游错误原文），既有分类分派零改动。
                super::session_error_recorder::record_occurrence(
                    &context.session_key,
                    trace_id,
                    turns_used,
                    active_model,
                    se_snapshot.as_ref(),
                    &err,
                );

                // （扩展计划）：provider 侧错误分类器先行。分派语义：
                //   Auth/Billing → 不进任何重试环直接终局（旧词表形态
                //     "invalid api key" 含 "invalid" 会误入 context 压缩环
                //     白烧 2 次重试；401/402 重试天然无意义），用户文案换
                //     可行动提示，原始错误继续走 history/observer/capture
                //     （诊断保真，同纪律）。
                //   RateLimit/Timeout/Overloaded → 并集进对应恢复环（分类器
                //     覆盖词表盲区：Gemini 配额 "exceeded your current quota"、
                //     gRPC "deadline exceeded" 等旧词表不认即终局的文案）。
                //   Format/None → 不借分类器分流（Format 终局与词表时代同
                //     宿），走既有词表路径原样兜底。
                // 分类器单点在 nemesis_utils::llm_error_class（providers 侧
                // classify_error 同源委托；nemesis-agent 生产代码看不见
                // providers——后者只是 dev-dependency）。
                let classified = nemesis_utils::llm_error_class::classify_llm_error(&err);
                match &classified {
                    // 403/内容风控终局（BUG-20261123-012）：Forbidden =
                    // 已认证但被拒（内容风控/权限/区域），重放同一请求必然
                    // 再拒——不进任何重试环；用户文案指到内容/权限面，
                    // 不是 key。风控原文不进对话历史（见
                    // error_history_content），防 flag 文本成为后续轮次的
                    // 连带触发物。
                    Some(nemesis_utils::llm_error_class::LlmErrorClass::Forbidden) => {
                        // 会话级封禁分支（2026-11-24 用户事故批）：封的是
                        // 上游会话身份不是请求——删除本轮/重发/改内容都解
                        // 不开，用户面提示直接给可行动出路（换会话身份），
                        // 避免死会话里反复删轮重试。普通 403 文案维持不变。
                        let hint = forbidden_user_hint(&err);
                        return Err(self
                            .finish_llm_error_no_retry(
                                instance,
                                context,
                                trace_id,
                                turns_used,
                                round_start,
                                err,
                                hint,
                                request_had_images,
                            )
                            .await);
                    }
                    Some(nemesis_utils::llm_error_class::LlmErrorClass::Auth) => {
                        // 凭据索要卡撤除（BUG-20261123-012）：Auth 类错误
                        // 不再让用户在对话里补 key——agent 侧无法验证输入
                        // 的安全性与作用域，且 403 撞认证词表曾驱动凭据卡
                        // 循环重放被拒请求（key 无关，重放必然再拒）。可
                        // 行动指引改指 Dashboard 模型管理页。
                        return Err(self
                            .finish_llm_error_no_retry(
                                instance,
                                context,
                                trace_id,
                                turns_used,
                                round_start,
                                err,
                                "认证失败（401）：请到 Dashboard → 模型管理检查/更新该模型的 API key，已停止重试",
                                request_had_images,
                            )
                            .await);
                    }
                    Some(nemesis_utils::llm_error_class::LlmErrorClass::Billing) => {
                        return Err(self
                            .finish_llm_error_no_retry(
                                instance,
                                context,
                                trace_id,
                                turns_used,
                                round_start,
                                err,
                                "计费失败（402）：请检查该模型账户余额或订阅状态，已停止重试",
                                request_had_images,
                            )
                            .await);
                    }
                    _ => {}
                }
                // 传输层盖章错误永不可能是 context 错误：`connect error`
                // （诚实化盖章，llm_error_class 早判分支同源锚）
                // = 请求根本没拿到 HTTP 响应，而 token/context/length/
                // invalid 全是**响应体**（应用层）特征词。盖章错误的根因链
                // 携带的词（rustls TLS 失败 "invalid peer certificate:
                // Expired/UnknownIssuer" 等）会被下面词表误判进 context
                // 压缩环——不退避立即重呼 2 次 + summary cache 被强制推进
                // （即便瞬断恢复后侥幸成功，会话上下文也被静默压缩），正确
                // 归宿是 transient 环（带退避、不动压缩状态）。分类器
                // Timeout 判定对压缩环此前兑现不到（它只在下方 else 臂
                // 取并集）——此闸补齐「双保险」的最后一臂。
                // StreamInterrupted 前缀短路：必须先于全部
                // 词表判定——这类错误的 Display 尾段携带模型生成的任意文本
                // （partial 全文），context 词表（"token"/"invalid"）、限流
                // 词表（"429"/"rate limit"）、auth 词表（"expired"）对整段
                // contains 匹配都会被内容污染误路由（对抗用例 /，设计
                // 文档）。用 starts_with 头行前缀锚——头行只含 provider
                // /model/reason 字段，不可被 partial 内容伪造。
                let is_stream_interrupted = is_stream_interrupted_error(&err_lower);
                let is_transport_connect_error = err_lower.contains("connect error");
                // （2026-11-06 设计 §1.2 D2） 触发条件 = 分类器
                // ContextOverflow ∪ 收窄后词表（token/context/length）。
                // - 并集：providers 侧 classify 已把 overflow 文案族
                //   （"prompt is too long"/中文「输入长度超出」等，单一
                //   真相源 nemesis-utils::llm_error_class）归入
                //   ContextOverflow——词表盲区由分类器补齐；
                // - 词表去 "invalid"（根修）：Format 类错误
                //   （"invalid request format: ..."）不再误入压缩环承受
                //   2 次必败重呼 + summary cache 被强制推进的破坏性副作用；
                //   含 invalid 的 overflow 文案由 D1 文案族覆盖
                //   （如 invalid_request_error: prompt is too long）。
                //   三词保留 = 未知 provider 文案兜底双保险。
                let classified_overflow = matches!(
                    &classified,
                    Some(nemesis_utils::llm_error_class::LlmErrorClass::ContextOverflow)
                );
                // 分类器可重试类命中 = 文案已被高特异性判据（状态码/精确
                // 模式）定性，泛词臂不得截胡。限流/超时文案携带 token 字样
                // 是现网常态（Anthropic RPM 限流原文 "Number of request
                // tokens has exceeded your per-minute rate limit" 即含
                // "tokens"），此前泛词 contains 会把这类错误抢在限流/瞬态
                // 环之前送进压缩环：2 次必败重呼（上下文没超限，压缩后照样
                // 429）+ summary cache 被强制推进（破坏性副作用），而真正
                // 对症的限流退避梯子/瞬态退避反而不走。泛词三件只服务
                // 「分类器 None」的未知 provider 文案兜底；RateLimit/
                // Timeout/Overloaded 在下方 else 臂各有自己的恢复环（分类
                // 器并集），此处禁入——BUG-20261123-011。
                let classified_retry_class = matches!(
                    &classified,
                    Some(
                        nemesis_utils::llm_error_class::LlmErrorClass::RateLimit
                            | nemesis_utils::llm_error_class::LlmErrorClass::Timeout
                            | nemesis_utils::llm_error_class::LlmErrorClass::Overloaded
                    )
                );
                let is_context_error = !is_stream_interrupted
                    && !is_transport_connect_error
                    && !classified_retry_class
                    && (classified_overflow
                        || ["token", "context", "length"]
                            .iter()
                            .any(|keyword| err_lower.contains(keyword)));

                if is_context_error {
                    // 器官 4a：context 压缩重试环（recovery.rs 方法）。
                    match self
                        .retry_after_context_error(
                            instance,
                            context,
                            trace_id,
                            active_model,
                            chat_opts,
                            voice_playback,
                            request_had_images,
                            turns_used,
                            round_start,
                            &active_provider,
                            cancel_token,
                            stream_sink.as_deref(),
                            err,
                        )
                        .await
                    {
                        Ok(resp) => {
                            // 会话错误记录（v1 纯追加）：压缩环救回——
                            // outcome 行 recovered_by。
                            super::session_error_recorder::record_outcome(
                                trace_id,
                                turns_used,
                                &super::session_error_recorder::SessionErrorOutcome::recovered(
                                    "context_compression",
                                    None,
                                ),
                            );
                            resp
                        }
                        Err(ev) => {
                            // 恢复环耗尽 Error 终局记录（Done=estop/取消
                            // 上抛，estop 全局豁免不记录）。
                            if let AgentEvent::Error(text) = &ev {
                                super::session_error_recorder::record_outcome(
                                    trace_id,
                                    turns_used,
                                    &super::session_error_recorder::SessionErrorOutcome::terminal(
                                        "context_compression_exhausted",
                                        None,
                                        Some(text.clone()),
                                    ),
                                );
                            }
                            return Err(ev);
                        }
                    }
                } else {
                    // ③ Transient-error retry (network / stream / 5xx). Retries
                    // do NOT consume turns_used — the per-iteration increment
                    // below happens once regardless of how many retries it took
                    // to get a successful response. Messages + tool_defs are
                    // rebuilt fresh because the first-attempt values were moved
                    // into the failed call.
                    let is_transient_error = [
                        "timeout",
                        "timed out",
                        "connection reset",
                        "broken pipe",
                        "connect error",
                        "connection refused",
                        "temporarily unavailable",
                        "reset by peer",
                        // 502/503/504 词边界命中（BUG-20261107-019，同 429）：
                        // 裸 contains 会把长数字里嵌的 503（如 "1503"）误判
                        // 瞬态——词表数字锚定纪律与 "status 500" 同门。
                        "502",
                        "503",
                        "504",
                        "service unavailable",
                        // 500 落 Unknown Display（"status 500: {body}"）——裸
                        // "500" 会误匹配 body 数字（5000 tokens 等），用锚定
                        // 格式。真机实证（安卓端 glm-5.3-flash）：
                        // GLM anthropic lane 间歇 500 api_error「网络错误，
                        // 请稍后重试」，一次终局直接抛给用户；providers 侧
                        // error_classifier::classify_by_status 早已把 500 归
                        // Overloaded（可重试），loop 侧词表必须同口径。
                        "status 500",
                        // 流中断兜底——前缀短路之外的
                        // 词表双保险（与 "connect error" 同款）：词表判定
                        // 不依赖 classify_llm_error 的入口短路也能独立命中
                        // transient 环。
                        "stream interrupted",
                        // 黑名单架构（2026-11-24 C1）同族双保险：
                        // "stream failure (model X):" 前缀化 Unknown
                        // （流内失败事件未收录文案/无 message 的翻转形态）
                        // 与上游原文 "stream was interrupted"（与本词表
                        // 既有 "stream interrupted" 一词之差，现网事故串
                        // 实证）——contains 匹配对 Display 中段照常命中。
                        "stream failure",
                        "stream was interrupted",
                    ]
                    .iter()
                    .any(|k| keyword_hit(&err_lower, k));

                    // ③a 429 限流重试环：
                    // 分类词表对齐 provider 侧。与 context-compression 环
                    // 的互斥由上方 `!classified_retry_class` 闸保证
                    // （BUG-20261123-011：旧注释假设「限流文案不含
                    // token/context/length」是错的——Anthropic RPM 限流
                    // 原文即含 "tokens"，该假设下限流文案被泛词劫进压缩环），
                    // 与 transient 词表不重叠。自此对
                    // StreamInterrupted 显式排除：其 Display 尾段携带的
                    // partial 全文可能含 "429"/"rate limit" 字样（模型
                    // 任意输出），误入限流环会把退避逻辑错用在流中断上。
                    // 数字关键词词边界命中（BUG-20261107-019）：裸
                    // contains("429") 把端口号 ":8429/" 的 connect error
                    // 误进限流环——connect error 必须走 transient 快速重试。
                    let is_rate_limit_error = !is_stream_interrupted
                        && RATE_LIMIT_ERROR_KEYWORDS
                            .iter()
                            .any(|k| keyword_hit(&err_lower, k));

                    // 分类器命中与词表判定取并集（RateLimit 优先序
                    // 不变；Overloaded 按 llm_error_class 既有口径：
                    // 状态码 5xx 形态 → transient 环，纯文案形态 →
                    // RateLimit 环——两形态与词表时代归宿一致）。
                    let classified_rate_limit = matches!(
                        &classified,
                        Some(nemesis_utils::llm_error_class::LlmErrorClass::RateLimit)
                    );
                    let classified_transient = matches!(
                        &classified,
                        Some(
                            nemesis_utils::llm_error_class::LlmErrorClass::Timeout
                                | nemesis_utils::llm_error_class::LlmErrorClass::Overloaded
                        )
                    );

                    // B66（2026-12-27）：网络不可达等待环分流——断网/路由
                    // 不可达形态进长等待环（预算内等网络恢复自动续跑），
                    // 不再落 transient 快速环 ≈7s 终局。优先级：限流优先
                    // （429 是上游明确信号，退避梯子对症）；流中断不进
                    // （partial 拼接续写语义留在 transient 环——一次只改
                    // 一个变量）；`network_wait_retries=0` = 禁环落回现行为
                    // （transient 快速重试）。connection refused / DNS 失败
                    // 不命中 `is_unreachable_error_shape`（形态表刻意排除
                    // ——等待无意义），天然留 transient。
                    let network_wait_enabled = self.current_network_wait_retries() > 0;
                    let is_network_wait = !is_stream_interrupted
                        && !is_rate_limit_error
                        && !classified_rate_limit
                        && network_wait_enabled
                        && is_unreachable_error_shape(&err);

                    // BUG-20261107-026：环接入 cancel/estop 中断面后，
                    // Err = 中断终局事件（Done 取消/急停），直接上抛给骨架
                    // push + 结束本 turn（与首呼两臂同型）；Ok 走既有耗尽
                    // 终局路径。transient 环额外带回实际发起的重试次数
                    // （终局文案分层用——connect error 类耗尽换可行动提示
                    // 时注明已自动重试几次；非 transient 路径恒 0）。
                    // 会话错误记录（v1 纯追加）：分支标签（recovered_by,
                    // terminal 出口名）——集中收口处使用，环内部零触碰。
                    let mut se_lane: (&'static str, &'static str) = ("unhandled", "unhandled");
                    let mut transient_retries = 0u32;
                    let (maybe_resp, mut last_err) = if is_rate_limit_error || classified_rate_limit
                    {
                        se_lane = ("rate_limit", "rate_limit_exhausted");
                        match self
                            .retry_rate_limited(
                                context,
                                instance,
                                &active_provider,
                                active_model,
                                chat_opts,
                                cancel_token,
                                stream_sink.as_deref(),
                                err,
                            )
                            .await
                        {
                            Ok(pair) => pair,
                            Err(ev) => return Err(ev),
                        }
                    } else if is_network_wait {
                        se_lane = ("network_wait", "network_wait_exhausted");
                        match self
                            .retry_network_wait(
                                context,
                                instance,
                                &active_provider,
                                active_model,
                                chat_opts,
                                cancel_token,
                                stream_sink.as_deref(),
                                err,
                            )
                            .await
                        {
                            Ok(pair) => pair,
                            Err(ev) => return Err(ev),
                        }
                    } else if is_transient_error || classified_transient {
                        se_lane = ("transient", "transient_exhausted");
                        match self
                            .retry_transient(
                                instance,
                                context,
                                &active_provider,
                                active_model,
                                chat_opts,
                                cancel_token,
                                stream_sink.as_deref(),
                                first_call_failed_after,
                                err,
                            )
                            .await
                        {
                            Ok((resp, e, r)) => {
                                transient_retries = r;
                                (resp, e)
                            }
                            Err(ev) => return Err(ev),
                        }
                    } else {
                        // B · 400 剥键回落重试（拍板 2026-11-09「千万不能
                        // 让用户手动去填」）：请求带非空非 off 强度档且端点
                        // 回 400（档位被拒）→ 剥掉 effort 键（= 端点默认
                        // 档，保守方向）重试一发。成功 = 本 turn 恢复执行
                        // 不中断；回落失败/闸拦 → 终局路径（错误文案由
                        // 下方 A 增强附探测建议）。
                        let effort_attached = chat_opts
                            .reasoning_effort
                            .as_deref()
                            .is_some_and(|e| !e.is_empty() && e != "off");
                        let effort_rejected_400 =
                            nemesis_utils::llm_error_class::extract_http_status(&err) == Some(400);
                        if effort_attached && effort_rejected_400 {
                            se_lane = ("effort_stripped", "effort_400_fell_through");
                            match self
                                .retry_effort_stripped(
                                    instance,
                                    context,
                                    &active_provider,
                                    active_model,
                                    chat_opts,
                                    cancel_token,
                                    stream_sink.as_deref(),
                                )
                                .await
                            {
                                Ok(Some(resp)) => (Some(resp), String::new()),
                                Ok(None) => (None, err.clone()),
                                Err(ev) => return Err(ev),
                            }
                        } else {
                            (None, err.clone())
                        }
                    };
                    if let Some(resp) = maybe_resp {
                        // 会话错误记录（v1 纯追加）：恢复环救回——outcome
                        // 行（transient 环带回实际重试次数；4b/effort 次数
                        // 不外露，诚实省略 retries 键）。
                        super::session_error_recorder::record_outcome(
                            trace_id,
                            turns_used,
                            &super::session_error_recorder::SessionErrorOutcome::recovered(
                                se_lane.0,
                                (transient_retries > 0).then_some(transient_retries),
                            ),
                        );
                        resp
                    } else {
                        // effort 探针保鲜层③（2026-11-09）：请求带强度档
                        // 且端点回 400 → 旧探针判定失真（词表拒绝/方言失配/
                        // 上游改校验），标 stale 让 UI 回落 ?。best-effort
                        // ——标记失败不影响终局语义。
                        if let Some(effort) = chat_opts.reasoning_effort.as_deref()
                            && !effort.is_empty()
                            && effort != "off"
                            && nemesis_utils::llm_error_class::extract_http_status(&last_err)
                                == Some(400)
                        {
                            // A · 400 文案附探测建议（拍板 2026-11-09）：
                            // 标记前先读 accepted（标记只写 stale 位不碰
                            // accepted，先后均可——读放前面是声明意图：
                            // 建议取自撞 400 时的记录快照）。
                            let accepted_hint = self.effort_probe_accepted(active_model);
                            self.mark_effort_probe_stale(active_model);
                            if let Some(accepted) = accepted_hint {
                                if accepted.is_empty() {
                                    // control=ignore：宽容端点，accepted 已
                                    // 作废清空——改口「档位实际不生效」。
                                    last_err.push_str(
                                        "（实测：该端点不校验思考档位键，宽容型——档位实际不生效）",
                                    );
                                } else {
                                    last_err.push_str(&format!(
                                        "（实测可用思考档位：{}；或选 off 关闭思考档）",
                                        accepted.join("/")
                                    ));
                                }
                            }
                        }
                        // Non-transient error, or transient retries exhausted.
                        warn!("[AgentLoop] LLM call failed: {}", last_err);
                        let error_round = turns_used + 1;
                        let error_duration = round_start.elapsed();
                        self.emit_observer_sync(crate::loop_executor::ObserverEvent::LlmResponse {
                            trace_id: trace_id.to_string(),
                            round: error_round,
                            duration_ms: error_duration.as_millis() as u64,
                            has_tool_calls: false,
                            content: format!("Error: {}", last_err),
                            tool_calls: vec![],
                            tool_calls_count: 0,
                            finish_reason: Some("error".to_string()),
                            usage: None,
                            raw_request_body: None,
                            raw_response_body: None,
                        })
                        .await;
                        // S16（2026-11-06 B29/B30 设计 §3）：流中断终局轮
                        // estimated 账本行——partial 非空 = ceil(N/4) 估算
                        // 注记行；空 partial = usage_missing 注记行；头行
                        // 解析失败零行不造数。token 列全 0 → 不入计价。
                        // 终局流中断判定以 **last_err 重算**（首错旗标
                        // `is_stream_interrupted` 只服务首呼定环）：混合
                        // 失败序列（首错 timeout/connect → 重试途中撞流
                        // 中断耗尽）下语义主体是末错——锚首错会把 partial
                        // 全文放进 history + 漏 S16 账本行。
                        // BUG-20261205-066。
                        let last_err_lower = last_err.to_lowercase();
                        let terminal_stream_interrupted =
                            is_stream_interrupted_error(&last_err_lower);
                        if terminal_stream_interrupted {
                            self.record_stream_interrupted_ledger_row(
                                context,
                                trace_id,
                                active_model,
                                &last_err,
                                error_duration,
                            );
                        }
                        // StreamInterrupted 终局 history 瘦身——只取
                        // Display 头行（首个 \n 之前，仅 provider/model/reason
                        // 元信息）进 history；partial 全文不进模型上下文
                        // （半截文本永不单独成为 assistant turn，设计文档
                        // ）。出站文本（下方 formatted）保留全文给用户；
                        // observer/capture 是观测面同样保留全文。
                        let history_err = if terminal_stream_interrupted {
                            last_err.lines().next().unwrap_or("").to_string()
                        } else {
                            last_err.clone()
                        };
                        instance.add_assistant_message(
                            &Self::error_history_content(&history_err),
                            Vec::new(),
                            None,
                        );
                        // [capture] Non-transient error or transient retries
                        // exhausted. Flush full last_err + trace_id.
                        if let Some(sink) = crate::capture_sink::CaptureSink::global() {
                            sink.flush(
                                &context.session_key,
                                "llm_call_failed",
                                Some(trace_id),
                                Some(last_err.as_str()),
                            );
                        }
                        // （多模态 ③）：同上——提示只进用户可见
                        // 文案，last_err 原文继续走 history / observer /
                        // capture。
                        // 2026-11-03 BUG 修复（b 面）：connect error 类耗尽
                        // 终局不再裸抛 `Error: connect error (…)`——用户面换
                        // 可行动提示（网络/代理/端点三查 + 注明已自动重试几
                        // 次），原始错误保真进 history / observer / capture
                        // （上方三处已用 last_err 原文，诊断保真与
                        // finish_llm_error_no_retry 同款分层）。流中断不适用
                        // （其文案走上方 history 瘦身 + 全文出站路径）。
                        let user_err = if !terminal_stream_interrupted
                            && transient_retries > 0
                            && last_err_lower.contains("connect error")
                        {
                            format!(
                                "Error: 无法连接模型服务（网络层错误），已自动重试 {} 次仍未成功。请检查网络连接、VPN/代理设置与服务端地址是否可达，然后重发消息（原始错误：{}）",
                                transient_retries, last_err
                            )
                        } else {
                            format!("Error: {}", last_err)
                        };
                        let formatted = context.format_rpc_message(&append_vision_fallback_hint(
                            user_err,
                            request_had_images,
                        ));
                        // 会话错误记录（v1 纯追加）：episode outcome 行——
                        // 终局出口 + 实际重试次数 + 出站终文案（estop/取消
                        // 臂不走此路）。
                        super::session_error_recorder::record_outcome(
                            trace_id,
                            turns_used,
                            &super::session_error_recorder::SessionErrorOutcome::terminal(
                                se_lane.1,
                                (transient_retries > 0).then_some(transient_retries),
                                Some(formatted.clone()),
                            ),
                        );
                        return Err(AgentEvent::Error(formatted));
                    }
                }
            }
        };

        // 器官 4d：post-hooks 终裁（原 982-1123 搬入）。
        self.run_llm_post_hooks_guarded(
            instance,
            context,
            trace_id,
            active_model,
            &active_provider,
            chat_opts,
            cancel_token,
            stream_sink.as_deref(),
            se_snapshot.as_ref(),
            turns_used,
            response,
        )
        .await
    }

    /// 器官 4a：context 压缩重试环（原 run_loop.rs 的 is_context_error 臂整体
    /// 搬入）。环内逐次 force_compression → 重建消息 → 重呼；重呼成功返回
    /// `Ok`；两次耗尽则完成原耗尽尾部（observer 错误事件 + history 落账 +
    /// capture flush + vision 兜底提示）后 `Err(Error(格式化文案))`。
    ///
    /// BUG-20261107-026：环接入 cancel/estop 中断面——环顶闸（取消/急停后
    /// 不再 force_compression 推进 summary cache、不再发新调用）+ 重呼 select
    /// 臂（在途调用可打断，sink 补 error 帧同首呼纪律）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn retry_after_context_error(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
        active_model: &str,
        chat_opts: &crate::types::ChatOptions,
        voice_playback: bool,
        request_had_images: bool,
        turns_used: u32,
        round_start: std::time::Instant,
        active_provider: &Arc<dyn LlmProvider>,
        cancel_token: &tokio_util::sync::CancellationToken,
        stream_sink: Option<&ProviderStreamSink>,
        err: String,
    ) -> Result<LlmResponse, AgentEvent> {
        // 订阅急停（首呼同款：owned Receiver 不借 guard；None=未接线 →
        // 等待臂永不 resolve）。
        let mut estop_rx = self.security.subscribe();
        // Attempt up to 2 retries with progressive history compression.
        let mut retry_count = 0u32;
        let max_retries = 2u32;
        let mut retry_err = err.clone();
        let mut got_response = None;

        // Notify user about compression.
        info!(
            "[AgentLoop] LLM context error, attempting compression and retry: {}",
            retry_err
        );

        while retry_count < max_retries {
            // BUG-20261107-026：环顶中断闸——取消/急停后不再推进压缩状态
            // （force_compression 是有副作用的：summary cache 逐次前进），
            // 也不再发新调用。
            if cancel_token.is_cancelled() {
                return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
            }
            if self.security.is_engaged() {
                return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
            }
            // Force-compress: advance the summary cache (tail → SMALL_K_FORCE,
            // then → 0 on a second pass). History is not mutated.
            // （2026-11-06 设计 §1.2 D3，G4 根修） 消费 force_compression
            // 的返回值（bool 在参数化形态 force_compression_opts；prefer_small
            // =false 维持自动路径主模型语义，N2 注记同源）——false = 无可推进
            // 内容（tail 已到底/边界不可前移，未触达 LLM），上下文未变，重呼
            // 注定同败（纯烧 token）→ 不再重呼，直接落既有耗尽臂（retry_err
            // 保持最后一次真实观测的错误，首轮即无进展时就是原 overflow 原文）。
            // 语义诚实：压缩已到底还报 overflow，重试改变不了任何输入。
            if !self
                .force_compression_opts(instance, false, &context.session_key)
                .await
            {
                warn!(
                    "[AgentLoop] Compression no-progress (context unchanged), skipping doomed re-call (attempt {})",
                    retry_count + 1
                );
                break;
            }
            retry_count += 1;
            // 上下文错误环每次重试发起计入会话统计（三环同口径）。
            // 无进展早停轮不计（未发起的调用不是 retry，统计与调用事实对齐）。
            self.bump_session_stats(
                &context.session_key,
                crate::session_stats::StatCounter::Retries,
            );

            // Rebuild messages from compressed history.
            let mut compressed_messages = self.build_messages(instance);

            // Re-apply voice playback prompt after compression.
            if voice_playback
                && let Some(last_user) = compressed_messages
                    .iter_mut()
                    .rev()
                    .find(|m| m.role == "user")
            {
                last_user.content.push_str("（语音播报模式已开启，请用简洁、便于口语播报的方式回复，避免使用代码块、表格等不适合语音的内容。）");
            }
            debug!(
                "[AgentLoop] Retry {}: sending {} messages after compression",
                retry_count,
                compressed_messages.len()
            );

            let retry_tool_defs = self.effective_tool_defs(instance);

            // ②A：压缩重试环内调用同样包超时（挂死连接有限
            // 重试后终局，不无限挂）。
            // BUG-20261107-026：重呼包 cancel/estop 臂（与首呼同构）——
            // chat future 被 drop 时包装器 Err 臂没机会跑，sink 显式补
            // error 帧让前端流半开收口（首呼臂同款纪律）。
            let chat_result = tokio::select! {
                result = self.chat_call_escalating(
                    self.current_provider_call_timeout_secs_override(Some(active_model)),
                    active_provider,
                    active_model,
                    compressed_messages,
                    Some(chat_opts.clone()),
                    retry_tool_defs,
                    &context.session_key,
                ) => result,
                _ = cancel_token.cancelled() => {
                    info!(
                        "[AgentLoop] LLM context retry call cancelled, retry_count={}",
                        retry_count
                    );
                    if let Some(sink) = stream_sink {
                        sink.error(CANCEL_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                }
                _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                    info!(
                        "[AgentLoop] E-stop engaged during LLM context retry call, retry_count={}",
                        retry_count
                    );
                    if let Some(sink) = stream_sink {
                        sink.error(ESTOP_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                }
            };
            match chat_result {
                Ok(resp) => {
                    got_response = Some(resp);
                    break;
                }
                Err(e) => {
                    retry_err = e;
                    warn!(
                        "[AgentLoop] LLM retry {} failed: {}",
                        retry_count, retry_err
                    );
                }
            }
        }

        match got_response {
            Some(resp) => Ok(resp),
            None => {
                warn!("[AgentLoop] All LLM retries exhausted: {}", retry_err);
                let error_round = turns_used + 1;
                let error_duration = round_start.elapsed();
                self.emit_observer_sync(crate::loop_executor::ObserverEvent::LlmResponse {
                    trace_id: trace_id.to_string(),
                    round: error_round,
                    duration_ms: error_duration.as_millis() as u64,
                    has_tool_calls: false,
                    content: format!("Error: {}", retry_err),
                    tool_calls: vec![],
                    tool_calls_count: 0,
                    finish_reason: Some("error".to_string()),
                    usage: None,
                    raw_request_body: None,
                    raw_response_body: None,
                })
                .await;
                instance.add_assistant_message(
                    &Self::error_history_content(&retry_err),
                    Vec::new(),
                    None,
                );
                // [capture] LLM retries exhausted (context-error
                // retry path). Flush the full retry_err — the raw
                // provider error, likely source of the user-visible
                // "tools" wording — plus trace_id to correlate with
                // request_logs/' now-complete failed round (组1).
                if let Some(sink) = crate::capture_sink::CaptureSink::global() {
                    sink.flush(
                        &context.session_key,
                        "llm_retry_exhausted",
                        Some(trace_id),
                        Some(retry_err.as_str()),
                    );
                }
                // （多模态 ③）：兜底提示只进用户可见
                // 文案；retry_err 原文继续走 history /
                // observer / capture（诊断不掺提示）。
                let formatted = context.format_rpc_message(&append_vision_fallback_hint(
                    format!("Error: {}", retry_err),
                    request_had_images,
                ));
                Err(AgentEvent::Error(formatted))
            }
        }
    }

    /// 进对话历史的错误行整形（BUG-20261123-012 批3③ 单点）。Forbidden
    /// 类错误原文**不进 history**——风控文案（"content was flagged"/策略
    /// 原句）反复进入模型上下文会让后续轮次被上游风控连带拒绝（flag 文本
    /// 本身成了触发物），终局改中性占位。其余错误维持 `Error: <原文>`
    /// 形态。出站用户文案 / observer / capture 三个面**不经过本函数**，
    /// 维持原文（诊断保真只封模型上下文面，分层与 StreamInterrupted
    /// history 瘦身同门）。
    fn error_history_content(err: &str) -> String {
        if nemesis_utils::llm_error_class::classify_llm_error(err)
            == Some(nemesis_utils::llm_error_class::LlmErrorClass::Forbidden)
        {
            "Error: 上游拒绝访问（403）：通常为内容风控/权限/区域限制——上游原文不写入对话历史，避免风控文案反复进入模型上下文".to_string()
        } else {
            format!("Error: {err}")
        }
    }

    /// 不可重试类（认证/计费）终局收尾——observer 错误事件 + history
    /// 落账 + capture flush 保留原始错误全文（诊断保真；history 面经
    /// [`Self::error_history_content`] 整形——Forbidden 换中性占位），
    /// 用户可见文案换可行动提示。终局仪式与 [`Self::call_llm_with_recovery`]
    /// 词表终局块同构（capture 事件名同为 "llm_call_failed"）。
    // allow 理由（clippy too_many_arguments）：9 参签名与既有词表终局块
    // 同构（observer 事件/history/capture 各需独立实参），聚合 struct 反而
    // 偏离同源形态、增加阅读跳转。
    #[allow(clippy::too_many_arguments)]
    async fn finish_llm_error_no_retry(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
        turns_used: u32,
        round_start: std::time::Instant,
        err: String,
        hint: &str,
        request_had_images: bool,
    ) -> AgentEvent {
        warn!("[AgentLoop] LLM call failed (no-retry class): {}", err);
        let error_round = turns_used + 1;
        let error_duration = round_start.elapsed();
        self.emit_observer_sync(crate::loop_executor::ObserverEvent::LlmResponse {
            trace_id: trace_id.to_string(),
            round: error_round,
            duration_ms: error_duration.as_millis() as u64,
            has_tool_calls: false,
            content: format!("Error: {}", err),
            tool_calls: vec![],
            tool_calls_count: 0,
            finish_reason: Some("error".to_string()),
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
        .await;
        instance.add_assistant_message(&Self::error_history_content(&err), Vec::new(), None);
        if let Some(sink) = crate::capture_sink::CaptureSink::global() {
            sink.flush(
                &context.session_key,
                "llm_call_failed",
                Some(trace_id),
                Some(err.as_str()),
            );
        }
        let formatted = context.format_rpc_message(&append_vision_fallback_hint(
            format!("Error: {}（原始错误：{}）", hint, err),
            request_had_images,
        ));
        // 会话错误记录（v1 纯追加）：no_retry 终局（Auth/Billing/Forbidden
        // 三类）——episode outcome 行 + 出站终文案。
        super::session_error_recorder::record_outcome(
            trace_id,
            turns_used,
            &super::session_error_recorder::SessionErrorOutcome::terminal(
                "no_retry",
                None,
                Some(formatted.clone()),
            ),
        );
        AgentEvent::Error(formatted)
    }

    /// 器官 4b：429 限流预算环（原 is_rate_limit_error 臂整体搬入）。梯子 +
    /// Retry-After 取 max + 显式进度 + 实时快照 + 预算硬上限（②B）；调用全
    /// 部包超时（②A）。成功返回 `Ok((Some(resp), 最终 last_err))`；次数/
    /// 预算耗尽返回 `Ok((None, 终局文案))`（「终局诚实」结构化标注，文案
    /// 逐字节保持）。
    ///
    /// BUG-20261107-026：环接入 cancel/estop 中断面（三检查点：环顶 + 等待
    /// sleep 臂 + 调用 select 臂）——急停后不再发新调用/白等梯子，Err =
    /// 中断终局事件直接上抛；中断出口与既有 stop 出口同守「环出口统一清
    /// 快照」不变量。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn retry_rate_limited(
        &self,
        context: &RequestContext,
        instance: &AgentInstance,
        active_provider: &Arc<dyn LlmProvider>,
        active_model: &str,
        chat_opts: &crate::types::ChatOptions,
        cancel_token: &tokio_util::sync::CancellationToken,
        stream_sink: Option<&ProviderStreamSink>,
        err: String,
    ) -> Result<(Option<LlmResponse>, String), AgentEvent> {
        // 订阅急停（首呼同款）。
        let mut estop_rx = self.security.subscribe();
        let mut last_err = err;
        let mut maybe_resp: Option<LlmResponse> = None;
        let max_retries = self.current_rate_limit_retries().max(0) as u32;
        let mut retries = 0u32;
        // 总预算（等待 + 调用累计）——
        // 0 = 不限；②A：单次调用超时——0 = 不设。
        let budget_secs = self.current_rate_limit_budget_secs();
        let call_timeout = self.current_provider_call_timeout_secs_override(Some(active_model));
        // tokio 时钟（非 std Instant）：sleep/timeout 都走
        // tokio 定时器，预算必须同源——否则 start_paused
        // 测试下预算永不推进，真实场景语义不变。
        let budget_started = tokio::time::Instant::now();
        let mut budget_exhausted = false;
        while retries < max_retries {
            // 停机感知（tokio 停机 panic 根修，同 transient 环）：
            // 循环顶先看停机令牌——stop 后不再继续盲试（限流梯子动辄数十
            // 秒等待，僵尸环会继续烧预算并重发调用）。
            if self.stop_token.is_cancelled() {
                self.clear_rate_limit_status(&context.session_key);
                return Ok((
                    None,
                    "[AgentLoop] stopped; LLM rate-limit retry aborted".to_string(),
                ));
            }
            // BUG-20261107-026：取消/急停环顶闸（stop 同位同型）——急停后
            // 不再发新调用，也不吃预算干等梯子。
            if cancel_token.is_cancelled() {
                self.clear_rate_limit_status(&context.session_key);
                return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
            }
            if self.security.is_engaged() {
                self.clear_rate_limit_status(&context.session_key);
                return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
            }
            // ②B：进入下一轮等待+调用前先看预算——预算是
            // 硬上限，超了直接终局（sleep 也要算进去，
            // 所以检查放循环头顶部）。
            if budget_secs > 0
                && budget_started.elapsed() >= std::time::Duration::from_secs(budget_secs)
            {
                budget_exhausted = true;
                warn!(
                    "[AgentLoop] rate-limit retry budget exhausted ({}s), giving up",
                    budget_secs
                );
                break;
            }
            retries += 1;
            // 限流环每次重试发起计入会话统计（同 transient 环口径）。
            self.bump_session_stats(
                &context.session_key,
                crate::session_stats::StatCounter::Retries,
            );
            let wait = rate_limit_wait_secs(&last_err, retries);
            // BUG-20261107-020：单次等待钳入剩余预算。预算硬上限的检查在
            // 循环顶，只看「已消耗」——管不住「本次将睡多久」。上游
            // Retry-After 可达小时/天级（月度配额耗尽的常见形态），裸取
            // 会让一次 sleep 直接突破预算（900s 硬上限名存实亡，turn 挂到
            // 上游指定时刻）。钳制后：上游要求 ≤ 剩余预算时精确遵从
            // （裁决⑧「遵从上游」语义不变），超出时截到剩余预算，下一轮
            // 循环顶预算检查按既有路径终局。
            let wait = if budget_secs > 0 {
                let remaining = budget_secs.saturating_sub(budget_started.elapsed().as_secs());
                wait.min(remaining)
            } else {
                wait
            };
            let label = rate_limit_display_label(&last_err);
            // 「显式进度」：每次重试对用户可见；B 端
            // outbound_tx 未装配 → 静默重试。
            // BUG-20261208-074：按本轮实效模型展示重试模型名，避免 detached 覆盖误报主模型。
            let display_model = self.current_display_model_override(Some(active_model));
            self.send_retry_progress(
                context,
                format!(
                    "⏳ {label}（{display_model}），第 {retries}/{max_retries} 次重试，等待 {wait} 秒…"
                ),
            )
            .await;
            info!(
                "[AgentLoop] LLM rate limited, retry {retries}/{max_retries} in {wait}s: {}",
                last_err
            );
            // BUG ①：实时快照（WSAPI
            // agent.retry_status）——切走切回后前端占位区
            // 可查「第 N/M 次重试」，不再是哑转圈。
            self.set_rate_limit_status(
                &context.session_key,
                RateLimitStatus {
                    retry: retries,
                    max_retries,
                    wait_secs: wait,
                    model: display_model,
                    label,
                    updated_at: std::time::Instant::now(),
                },
            );
            // 等待 sleep 与停机令牌 select（根修，同 transient
            // 环）：stop() 后立即退出重试环——不再新注册 timer（runtime
            // 停机窗口里 timer 首次 poll = TimerEntry panic），也不再对
            // 已停机的 loop 重发调用。快照已在上方 set_rate_limit_status
            // 写入，退出前必须清（环出口统一清快照的不变量）。
            // 臂序铁律：cancelled 第一——select! 按书写顺序 poll，sleep
            // 在前的话停机后被唤醒的 poll 会先注册 timer（panic 点），
            // 轮不到 cancelled 臂。
            // BUG-20261107-026：取消/急停臂（急停不打断限流梯子 = 急停后
            // 环白等最长 900s 预算并在醒后继续发调用——中断面缺口主点位）。
            tokio::select! {
                _ = self.stop_token.cancelled() => {
                    self.clear_rate_limit_status(&context.session_key);
                    return Ok((
                        None,
                        "[AgentLoop] stopped during LLM rate-limit retry backoff; call aborted"
                            .to_string(),
                    ));
                }
                // BUG-20261107-026：取消/急停臂（急停不打断限流梯子 = 急停后
                // 环白等最长 900s 预算并在醒后继续发调用——中断面缺口主点位）。
                _ = cancel_token.cancelled() => {
                    self.clear_rate_limit_status(&context.session_key);
                    return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                }
                _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                    self.clear_rate_limit_status(&context.session_key);
                    return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(wait)) => {}
            }
            // 消息 + tool_defs 重建（首捕值已随失败调用
            // move，同 transient 环纪律）。
            let r_msgs = self.build_messages(instance);
            let r_tools = self.effective_tool_defs(instance);
            // 单次调用包超时（统一走
            // chat_call_bounded）——上游 429 后连接挂起
            // （不回响应体）时不再无限等待（实测挂死 27
            // 分钟）；超时按该次重试失败计，走既有环
            // （次数/预算双重有界）。
            // BUG-20261107-026：调用包 cancel/estop 臂（与首呼同构）；
            // chat future 被 drop 时包装器 Err 臂没机会跑，sink 显式补
            // error 帧让前端流半开收口。
            let call_result = tokio::select! {
                result = self.chat_call_escalating(
                    call_timeout,
                    active_provider,
                    active_model,
                    r_msgs,
                    Some(chat_opts.clone()),
                    r_tools,
                    &context.session_key,
                ) => result,
                // BUG-20261107-026：调用包 cancel/estop 臂（与首呼同构）；
                // chat future 被 drop 时包装器 Err 臂没机会跑，sink 显式补
                // error 帧让前端流半开收口。
                _ = cancel_token.cancelled() => {
                    self.clear_rate_limit_status(&context.session_key);
                    if let Some(sink) = stream_sink {
                        sink.error(CANCEL_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                }
                _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                    self.clear_rate_limit_status(&context.session_key);
                    if let Some(sink) = stream_sink {
                        sink.error(ESTOP_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                }
            };
            match call_result {
                Ok(resp) => {
                    maybe_resp = Some(resp);
                    break;
                }
                Err(e) => {
                    last_err = e;
                    warn!(
                        "[AgentLoop] rate-limit retry {retries}/{max_retries} failed: {}",
                        last_err
                    );
                }
            }
        }
        // BUG ①：环出口统一清快照（成功 break /
        // 次数耗尽 / 预算终局三路都过这里；E-STOP abort
        // 路径由读侧过期兜底）。
        self.clear_rate_limit_status(&context.session_key);
        if maybe_resp.is_none() {
            // 「终局诚实」：结构化标注，不再裸抛
            // 原始错误。标签按最后错误的真类（限流/过载）。
            let label = rate_limit_display_label(&last_err);
            last_err = if budget_exhausted {
                format!(
                    "{label}，重试总时长超过 {budget_secs} 秒预算（已重试 {retries} 次），停止重试"
                )
            } else {
                format!("{label}，已重试 {retries} 次：{}", last_err)
            };
        }
        Ok((maybe_resp, last_err))
    }

    /// B66（2026-12-27）：网络不可达等待环——断网/路由不可达形态在预算内
    /// 等待网络恢复，恢复后自动续跑同一调用（探测性重试：调用成功即出环，
    /// 无需独立网络探测——失败继续等）。限流环
    /// ([`Self::retry_rate_limited`]) 逐臂同构：环顶三闸（stop/cancel/
    /// estop）+ 预算检查与单次等待钳制 + 进度帧 + 实时快照 + 调用包
    /// cancel/estop 臂 + 环出口清快照 + 重试不耗 turns_used。差异：等待
    /// 梯子取 [`network_wait_ladder_secs`]（无 Retry-After 语义——上游不会
    /// 告诉你网络什么时候恢复）；终局文案「网络不可达」分层（预算耗尽 /
    /// 次数耗尽）。返回与限流环同型：`Ok((resp, last_err))`（resp=None =
    /// 环耗尽走调用方终局路径），`Err` = 中断终局事件。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn retry_network_wait(
        &self,
        context: &RequestContext,
        instance: &AgentInstance,
        active_provider: &Arc<dyn LlmProvider>,
        active_model: &str,
        chat_opts: &crate::types::ChatOptions,
        cancel_token: &tokio_util::sync::CancellationToken,
        stream_sink: Option<&ProviderStreamSink>,
        err: String,
    ) -> Result<(Option<LlmResponse>, String), AgentEvent> {
        // 订阅急停（首呼同款）。
        let mut estop_rx = self.security.subscribe();
        let mut last_err = err;
        let mut maybe_resp: Option<LlmResponse> = None;
        let max_retries = self.current_network_wait_retries().max(0) as u32;
        let mut retries = 0u32;
        // 总预算（等待 + 调用累计）——0 = 不限。
        let budget_secs = self.current_network_wait_budget_secs();
        let call_timeout = self.current_provider_call_timeout_secs_override(Some(active_model));
        // tokio 时钟（非 std Instant）：sleep/timeout 都走 tokio 定时器，
        // 预算必须同源——否则 start_paused 测试下预算永不推进，真实场景
        // 语义不变（限流环同注）。
        let budget_started = tokio::time::Instant::now();
        let mut budget_exhausted = false;
        while retries < max_retries {
            // 环顶三闸（stop/cancel/estop，限流环逐臂同构）：停机后不再
            // 盲试（梯子动辄数十秒等待，僵尸环会继续烧预算并重发调用）。
            if self.stop_token.is_cancelled() {
                self.clear_rate_limit_status(&context.session_key);
                return Ok((
                    None,
                    "[AgentLoop] stopped; LLM network-wait retry aborted".to_string(),
                ));
            }
            if cancel_token.is_cancelled() {
                self.clear_rate_limit_status(&context.session_key);
                return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
            }
            if self.security.is_engaged() {
                self.clear_rate_limit_status(&context.session_key);
                return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
            }
            // 预算硬上限：循环顶检查「已消耗」；单次等待另钳剩余预算。
            if budget_secs > 0
                && budget_started.elapsed() >= std::time::Duration::from_secs(budget_secs)
            {
                budget_exhausted = true;
                warn!(
                    "[AgentLoop] network-wait retry budget exhausted ({}s), giving up",
                    budget_secs
                );
                break;
            }
            retries += 1;
            // 探测发起计入会话统计（同限流/transient 口径）。
            self.bump_session_stats(
                &context.session_key,
                crate::session_stats::StatCounter::Retries,
            );
            let wait = network_wait_ladder_secs(retries);
            // 单次等待钳入剩余预算（限流环 BUG-20261107-020 同款）：
            // 预算硬上限管不住「本次将睡多久」，超出时截到剩余预算，
            // 下一轮循环顶预算检查按既有路径终局。
            let wait = if budget_secs > 0 {
                let remaining = budget_secs.saturating_sub(budget_started.elapsed().as_secs());
                wait.min(remaining)
            } else {
                wait
            };
            let label = "网络等待";
            // 「显式进度」：每次探测对用户可见；B 端 outbound_tx 未装配
            // → 静默重试。note_kind 复用 rate_limit（receipt 瞬态帧，
            // 前端徽标按文本显示，零前端改动）。
            let display_model = self.current_display_model_override(Some(active_model));
            self.send_retry_progress(
                context,
                format!(
                    "⏳ {label}（{display_model}），第 {retries}/{max_retries} 次探测，等待 {wait} 秒…"
                ),
            )
            .await;
            info!(
                "[AgentLoop] network unreachable, probe {retries}/{max_retries} in {wait}s: {}",
                last_err
            );
            // 实时快照（WSAPI agent.retry_status；label 复用 RateLimitStatus
            // 的 &'static str 槽——「网络等待」文本经既有展示链直达前端）。
            self.set_rate_limit_status(
                &context.session_key,
                RateLimitStatus {
                    retry: retries,
                    max_retries,
                    wait_secs: wait,
                    model: display_model,
                    label,
                    updated_at: std::time::Instant::now(),
                },
            );
            // 等待 sleep 与停机令牌 select（臂序铁律：cancelled 第一——
            // select! 按书写顺序 poll，sleep 在前的话停机后被唤醒的 poll
            // 会先注册 timer = TimerEntry panic；限流环同注）。
            tokio::select! {
                _ = self.stop_token.cancelled() => {
                    self.clear_rate_limit_status(&context.session_key);
                    return Ok((
                        None,
                        "[AgentLoop] stopped during LLM network-wait retry backoff; call aborted"
                            .to_string(),
                    ));
                }
                _ = cancel_token.cancelled() => {
                    self.clear_rate_limit_status(&context.session_key);
                    return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                }
                _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                    self.clear_rate_limit_status(&context.session_key);
                    return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(wait)) => {}
            }
            // 消息 + tool_defs 重建（首捕值已随失败调用 move，同限流/
            // transient 纪律）。
            let r_msgs = self.build_messages(instance);
            let r_tools = self.effective_tool_defs(instance);
            // 单次调用包超时 + cancel/estop 臂（限流环逐臂同构）。
            let call_result = tokio::select! {
                result = self.chat_call_escalating(
                    call_timeout,
                    active_provider,
                    active_model,
                    r_msgs,
                    Some(chat_opts.clone()),
                    r_tools,
                    &context.session_key,
                ) => result,
                _ = cancel_token.cancelled() => {
                    self.clear_rate_limit_status(&context.session_key);
                    if let Some(sink) = stream_sink {
                        sink.error(CANCEL_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                }
                _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                    self.clear_rate_limit_status(&context.session_key);
                    if let Some(sink) = stream_sink {
                        sink.error(ESTOP_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                }
            };
            match call_result {
                Ok(resp) => {
                    maybe_resp = Some(resp);
                    break;
                }
                Err(e) => {
                    last_err = e;
                    warn!(
                        "[AgentLoop] network-wait probe {retries}/{max_retries} failed: {}",
                        last_err
                    );
                }
            }
        }
        // 环出口统一清快照（成功 break / 次数耗尽 / 预算终局三路都过这里；
        // E-STOP abort 路径由读侧过期兜底——限流环同注）。
        self.clear_rate_limit_status(&context.session_key);
        if maybe_resp.is_none() {
            // 「终局诚实」：预算耗尽 / 次数耗尽分层（限流环同型），原始
            // 错误保留（诊断保真）。
            last_err = if budget_exhausted {
                format!(
                    "网络不可达，等待网络恢复超过 {budget_secs} 秒预算（已探测 {retries} 次），停止等待"
                )
            } else {
                format!("网络不可达，已探测 {retries} 次：{}", last_err)
            };
        }
        Ok((maybe_resp, last_err))
    }

    /// B · 400 剥键回落重试（拍板 2026-11-09「千万不能让用户手动去填」）：
    /// 调用方已确认 400 且请求带非空非 off 强度档——剥掉 `reasoning_effort`
    /// 键（= off = 端点默认档，保守方向）重试**一发**，不循环（回落再撞
    /// 400 说明问题不止档位键，盲试只是烧预算）。成功 = 本 turn 恢复执行
    /// 并标 stale（UI 显「探针已失效，请重探」→ 重探走 C 自动修正闭环，
    /// 不往 LLM 回复里掺注记文本）；失败 = `Ok(None)` 落回调用方终局
    /// 路径（原 400 文案 + A 增强）。环顶三闸 + 调用包 cancel/estop 臂
    /// 与 retry_transient 同型。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn retry_effort_stripped(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        active_provider: &Arc<dyn LlmProvider>,
        active_model: &str,
        chat_opts: &crate::types::ChatOptions,
        cancel_token: &tokio_util::sync::CancellationToken,
        stream_sink: Option<&ProviderStreamSink>,
    ) -> Result<Option<LlmResponse>, AgentEvent> {
        // 环顶三闸（stop/取消/急停后不再发起任何新调用）。
        if self.stop_token.is_cancelled() {
            return Ok(None);
        }
        if cancel_token.is_cancelled() {
            return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
        }
        if self.security.is_engaged() {
            return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
        }
        let mut estop_rx = self.security.subscribe();
        self.bump_session_stats(
            &context.session_key,
            crate::session_stats::StatCounter::Retries,
        );
        info!(
            "[AgentLoop] effort 档位被端点拒绝（400），剥键回落重试一次：model={} effort={:?}",
            active_model, chat_opts.reasoning_effort
        );
        let mut stripped = chat_opts.clone();
        stripped.reasoning_effort = None;
        let r_msgs = self.build_messages(instance);
        let r_tools = self.effective_tool_defs(instance);
        let call_timeout = self.current_provider_call_timeout_secs_override(Some(active_model));
        let chat_result = tokio::select! {
            result = self.chat_call_escalating(
                call_timeout,
                active_provider,
                active_model,
                r_msgs,
                Some(stripped),
                r_tools,
                &context.session_key,
            ) => result,
            // 调用包 cancel/estop 臂（与首呼/重试环同构）；chat future
            // 被 drop 时包装器 Err 臂没机会跑，sink 显式补 error 帧让
            // 前端流半开收口。
            _ = cancel_token.cancelled() => {
                if let Some(sink) = stream_sink {
                    sink.error(CANCEL_SINK_MSG);
                }
                return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
            }
            _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                if let Some(sink) = stream_sink {
                    sink.error(ESTOP_SINK_MSG);
                }
                return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
            }
        };
        match chat_result {
            Ok(resp) => {
                // 回落成功也标 stale（保鲜层③）：端点刚证明它严格校验该
                // 键（拒绝配置值），探针记录与之冲突时 UI 以 ? 提示重探
                // ——重探后 C 自动修正配置，下一轮 check_config_reload
                // 捡到新档位自愈。best-effort：标记失败不影响本 turn。
                self.mark_effort_probe_stale(active_model);
                Ok(Some(resp))
            }
            Err(e) => {
                // 不吞也不换文案：终局仍展示原 400（根因更准），回落
                // 失败只进日志现场。
                info!("[AgentLoop] effort 剥键回落重试仍失败: {}", e);
                Ok(None)
            }
        }
    }

    /// 器官 4c：transient 退避环（原 is_transient_error 臂整体搬入）。P3B
    /// 撞墙检测 + 退避资格（<1s 立即拒绝不退避，≥1s 按 1s/2s/4s 退避；
    /// 网络不可达形态按错误形态补资格，见
    /// [`is_unreachable_error_shape`]）+ 调用包超时。成功/耗尽返回
    /// `Ok((Option, 最终 last_err, 实际发起的重试次数))`——重试次数供终局
    /// 文案分层用（耗尽出口 retries 恒 ==MAX_TRANSIENT_RETRIES）。
    ///
    /// BUG-20261107-026：环接入 cancel/estop 中断面（三检查点同限流环）；
    /// Err = 中断终局事件直接上抛。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn retry_transient(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        active_provider: &Arc<dyn LlmProvider>,
        active_model: &str,
        chat_opts: &crate::types::ChatOptions,
        cancel_token: &tokio_util::sync::CancellationToken,
        stream_sink: Option<&ProviderStreamSink>,
        first_call_failed_after: std::time::Duration,
        err: String,
    ) -> Result<(Option<LlmResponse>, String, u32), AgentEvent> {
        // 订阅急停（首呼同款）。
        let mut estop_rx = self.security.subscribe();
        let mut last_err = err;
        let mut maybe_resp: Option<LlmResponse> = None;
        info!(
            "[AgentLoop] LLM transient error, retrying up to {} times: {}",
            MAX_TRANSIENT_RETRIES, last_err
        );
        // P3B 撞墙检测：prev 带入首次调用的失败
        // 时长——相邻两次失败几乎同时长（±1s）= 大概率固定
        // 超时阈值拦截（provider timeout / 上游网关 / CC
        // Switch 类代理的固定超时），继续盲重试只是重复烧墙。
        // 双端真机实证：评审 LLM 连续 4 次精确 120.01s
        // 超时——根因 anthropic lane 默认 120s（已另行根修
        // 为全 lane 600s + per-model timeout_secs 覆盖）。
        let mut prev_fail_after = Some(first_call_failed_after);
        let mut retries = 0u32;
        // ②A：transient 环内调用同样包超时——挂死的
        // 「真网络等待」形态不再把有限重试环变成无限挂。
        let call_timeout = self.current_provider_call_timeout_secs_override(Some(active_model));
        // 流中断拼接续写——首错为流中断且
        // partial 可续（非空、无半截 tool_calls）且开关开（默认开，
        // `agents.stream_concat_retry` 可回退）时，每次重试请求在末尾追加
        // assistant(partial) + user(续写提示)（同族语义），成功后把
        // partial 前拼到续写段（history/出站只见完整文本；r_msgs 是局部
        // 变量不落 instance history，无重复 turn）。重试再撞流中断 → 新
        // partial 合并（续写片段累积在前缀后；模型复述前缀则识别为重生成
        // 防重复，BUG-20261107-028）。环外读取开关 + 首错解析一次。
        let concat_enabled = self.current_stream_concat_retry();
        let mut partial = if concat_enabled {
            extract_stream_partial(&last_err).filter(|p| !p.has_tool_calls)
        } else {
            None
        };
        if let Some(p) = &partial {
            info!(
                "[AgentLoop] 流中断拼接续写：partial {} 字符作 assistant 前缀续写（agents.stream_concat_retry 开）",
                p.content.chars().count()
            );
        }
        // 退避资格（CI 实调）：失败耗时 <1s =
        // 上游**立即**拒绝（连接拒绝 / DNS / mock 类）——
        // sleep 无意义（门已关上，等待解决不了），立即重试；
        // ≥1s = 真网络等待（上游在挣扎），按 1s/2s/4s 退避
        // 才有效。不设门槛的副作用实锤：integration
        // gateway/concurrent 5 会话共享 legacy session 串行
        // 处理，mock 立即失败链从 40ms 膨胀到 8s，5×8s 推出
        // 30s 窗口（首挂；历史 3 连 PASS）。与 P3B 撞墙
        // 检测同哲学：立即失败的重试无效信号更早暴露。
        // 2026-11-03 BUG 修复（耗时判据盲区）：网络不可达
        // （os error 10051 等，11ms 内失败）被耗时判据误归
        // 「立即拒绝」3 次瞬发烧完——但它是真网络等待类瞬态
        // （网卡/VPN 恢复在秒级窗口内见效，退避有效），按错误
        // 形态补资格（is_unreachable_error_shape）；连接拒绝/
        // DNS 刻意不收（等待解决不了 + CI mock 立即失败链
        // 依赖瞬发语义不膨胀墙钟）。
        let mut backoff_eligible = first_call_failed_after >= std::time::Duration::from_secs(1)
            || is_unreachable_error_shape(&last_err);
        while retries < MAX_TRANSIENT_RETRIES {
            // 停机感知（tokio 停机 panic 根修）：循环顶先看停机
            // 令牌——立即拒绝形态（backoff_eligible=false，无 sleep）也会在
            // stop 后继续盲试，闸必须在环顶而不是只在退避处。
            if self.stop_token.is_cancelled() {
                self.clear_rate_limit_status(&context.session_key);
                return Ok((
                    None,
                    "[AgentLoop] stopped; LLM transient retry aborted".to_string(),
                    retries,
                ));
            }
            // BUG-20261107-026：取消/急停环顶闸（stop 同位同型）——立即
            // 拒绝形态（无 sleep 可打断）同样必须在这里挡住。
            if cancel_token.is_cancelled() {
                self.clear_rate_limit_status(&context.session_key);
                return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
            }
            if self.security.is_engaged() {
                self.clear_rate_limit_status(&context.session_key);
                return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
            }
            retries += 1;
            // transient 环每次重试发起计入会话统计（含最终失败的重试
            // ——重试次数语义 = 发起数，不是成功数）。
            self.bump_session_stats(
                &context.session_key,
                crate::session_stats::StatCounter::Retries,
            );
            // BUG-3（2026-11-25 远程 home 取证）「显式进度」三板斧（与
            // rate-limit 环同款）：真网络等待形态每轮退避 1/2/4s + 每次
            // 调用最长 600s，用户此前只见哑转圈（11-25 现场：630s 超时
            // 首呼 × 重试环，前端 18 分钟零反馈）。立即拒绝形态（亚秒级
            // 重试）刻意不发——闪徽标是噪声。①用户面进度帧（文案对齐
            // 前端 parseRateLimitFrame 正则，复用徽标+倒计时渲染，前端
            // 零改动）；②WSAPI agent.retry_status 实时快照；③快照清理
            // = 全出口 clear（下方各 return + 环出口统一，同 rate-limit
            // 环不变量）。
            let backoff_secs = 1u64 << (retries - 1).min(2);
            if backoff_eligible {
                let label = "上游异常";
                // BUG-20261208-074：按本轮实效模型展示重试模型名。
                let display_model = self.current_display_model_override(Some(active_model));
                self.send_retry_progress(
                    context,
                    format!(
                        "⏳ {label}（{display_model}），第 {retries}/{MAX_TRANSIENT_RETRIES} 次重试，等待 {backoff_secs} 秒…"
                    ),
                )
                .await;
                info!(
                    "[AgentLoop] LLM transient retry {retries}/{MAX_TRANSIENT_RETRIES} in {backoff_secs}s: {}",
                    last_err
                );
                self.set_rate_limit_status(
                    &context.session_key,
                    RateLimitStatus {
                        retry: retries,
                        max_retries: MAX_TRANSIENT_RETRIES,
                        wait_secs: backoff_secs,
                        model: display_model,
                        label,
                        updated_at: std::time::Instant::now(),
                    },
                );
            }
            // 429 文档关联隐患 1（可重试类统一设计）：transient
            // 环对真网络等待加 1s/2s/4s 小退避——此前无 sleep
            // 立即重发，对上游抖动基本无效。立即拒绝（见
            // backoff_eligible）不退避。测试经 tokio
            // start_paused 自动推进，零等待。
            if backoff_eligible {
                // 退避 sleep 与停机令牌 select：stop() 后立即退出重试环，
                // 不再新注册 timer（runtime 停机窗口里 timer 首次 poll =
                // TimerEntry panic）。这条是 process_direct 直调任务
                // （moderator/guardian/headless，不在 turn_task_handles、
                // abort 覆盖不到）在停机时的唯一出口。
                // 臂序铁律：cancelled 第一——select! 按书写顺序 poll，sleep
                // 在前的话停机后被唤醒的 poll 会先注册 timer（panic 点），
                // 轮不到 cancelled 臂。
                let backoff = std::time::Duration::from_secs(backoff_secs);
                tokio::select! {
                    _ = self.stop_token.cancelled() => {
                        self.clear_rate_limit_status(&context.session_key);
                        return Ok((
                            None,
                            "[AgentLoop] stopped during LLM transient retry backoff; call aborted"
                                .to_string(),
                            retries,
                        ));
                    }
                    // BUG-20261107-026：取消/急停臂——急停后不再白等退避
                    // 梯子，立即中断本 turn。
                    _ = cancel_token.cancelled() => {
                        self.clear_rate_limit_status(&context.session_key);
                        return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                    }
                    _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                        self.clear_rate_limit_status(&context.session_key);
                        return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                    }
                    _ = tokio::time::sleep(backoff) => {}
                }
            }
            let mut r_msgs = self.build_messages(instance);
            // 拼接续写——partial 作 assistant 前缀 + 续写提示（局部
            // messages，不落 instance history；成功后前拼出完整文本）。
            if let Some(p) = &partial {
                r_msgs.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: p.content.clone(),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    images: Vec::new(),
                });
                r_msgs.push(LlmMessage {
                    role: "user".to_string(),
                    content: STREAM_CONTINUE_PROMPT.to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    images: Vec::new(),
                });
            }
            let r_tools = self.effective_tool_defs(instance);
            let attempt_start = std::time::Instant::now();
            // BUG-20261107-026：调用包 cancel/estop 臂（与首呼同构）；
            // chat future 被 drop 时包装器 Err 臂没机会跑，sink 显式补
            // error 帧让前端流半开收口。
            let chat_result = tokio::select! {
                result = self.chat_call_escalating(
                    call_timeout,
                    active_provider,
                    active_model,
                    r_msgs,
                    Some(chat_opts.clone()),
                    r_tools,
                    &context.session_key,
                ) => result,
                // BUG-20261107-026：调用包 cancel/estop 臂（与首呼同构）；
                // chat future 被 drop 时包装器 Err 臂没机会跑，sink 显式补
                // error 帧让前端流半开收口。
                _ = cancel_token.cancelled() => {
                    self.clear_rate_limit_status(&context.session_key);
                    if let Some(sink) = stream_sink {
                        sink.error(CANCEL_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                }
                _ = Self::wait_estop_engaged(estop_rx.as_mut()) => {
                    self.clear_rate_limit_status(&context.session_key);
                    if let Some(sink) = stream_sink {
                        sink.error(ESTOP_SINK_MSG);
                    }
                    return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                }
            };
            match chat_result {
                Ok(resp) => {
                    let mut resp = resp;
                    // 拼接出完整文本（partial 是失败请求已产出的工作
                    // 成果；续写段只是后半截）。usage 只记续写轮（失败请求
                    // 的 usage 随错误丢失——诚实边界，终端计费以 providers
                    // 上报为准）。
                    if let Some(p) = &partial {
                        resp.content = format!("{}{}", p.content, resp.content);
                    }
                    maybe_resp = Some(resp);
                    break;
                }
                Err(e) => {
                    last_err = e;
                    // BUG-20261107-028：重试再撞流中断时新 partial 按「合并」
                    // 语义更新，不再直接覆盖。带 assistant(prev) 前缀的请求
                    // 再撞中断，新 partial 是续写片段（STREAM_CONTINUE_PROMPT
                    // 「no recap」契约）而非完整重生成——覆盖会把 prev 从最终
                    // 拼接产物静默丢掉（用户可见输出缺首段）；合并 = prev +
                    // new。若模型违约复述了前缀（new 以 prev 开头），按重生
                    // 成取 new 单独值防重复。prev 为 None（上轮从头重试）时
                    // 新 partial 直接生效。撞其他 transient（timeout 等）→
                    // extract None → 回退从头；不可续形态（tc 标记）同回退。
                    if concat_enabled {
                        partial = match extract_stream_partial(&last_err)
                            .filter(|p| !p.has_tool_calls)
                        {
                            Some(new) => match partial.take() {
                                Some(prev) if new.content.starts_with(&prev.content) => Some(new),
                                Some(prev) => Some(StreamPartial {
                                    content: format!("{}{}", prev.content, new.content),
                                    has_tool_calls: false,
                                }),
                                None => Some(new),
                            },
                            None => None,
                        };
                    }
                    let failed_after = attempt_start.elapsed();
                    // 下一轮退避资格按本次实际耗时重判
                    // （立即拒绝 ↔ 真等待可能在重试间切换）；
                    // 网络不可达形态同资格（与初始闸同判据）。
                    backoff_eligible = failed_after >= std::time::Duration::from_secs(1)
                        || is_unreachable_error_shape(&last_err);
                    if let Some(prev) = prev_fail_after
                        && prev.abs_diff(failed_after) <= std::time::Duration::from_secs(1)
                    {
                        warn!(
                            "[AgentLoop] ⚠ 疑似固定超时阈值拦截：相邻两次失败时长几乎相同（前次 {:.1}s / 本次 {:.1}s），重试大概率无效——检查模型条目 timeout_secs / provider 超时与上游可用性，而不是继续重试。最后错误: {}",
                            prev.as_secs_f32(),
                            failed_after.as_secs_f32(),
                            last_err
                        );
                    }
                    prev_fail_after = Some(failed_after);
                    warn!(
                        "[AgentLoop] transient retry {}/{} failed: {}",
                        retries, MAX_TRANSIENT_RETRIES, last_err
                    );
                }
            }
        }
        // BUG-3：环出口统一清快照（成功 break / 次数耗尽两路都过这里；
        // 各 return 中断路径已逐点清，读侧过期兜底剩余漏网）——同
        // rate-limit 环出口不变量。
        self.clear_rate_limit_status(&context.session_key);
        Ok((maybe_resp, last_err, retries))
    }

    /// 器官 4d：LLM post-hooks 受守卫终裁（原 run_loop.rs 982-1123 搬入）。
    /// Allow 采纳终稿；Block → `Err(Done(HOOK BLOCKED…))`；Retry 预算内重建
    /// 消息（# Hook feedback 注入）+ 全量 defs 折叠重呼，重呼 cancel/estop
    /// 臂与首呼同构（`Err`）；重呼失败 fail-open 保留原响应。
    /// `stream_sink`：重呼两臂的 sink 补帧（BUG-20261107-026——chat future
    /// 被 drop 时包装器 Err 臂不跑，显式补 error 帧同首呼纪律）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_llm_post_hooks_guarded(
        &self,
        instance: &AgentInstance,
        context: &RequestContext,
        trace_id: &str,
        active_model: &str,
        active_provider: &Arc<dyn LlmProvider>,
        chat_opts: &crate::types::ChatOptions,
        cancel_token: &tokio_util::sync::CancellationToken,
        stream_sink: Option<&ProviderStreamSink>,
        se_snapshot: Option<&super::session_error_recorder::SessionErrorRequestSnapshot>,
        turns_used: u32,
        mut response: LlmResponse,
    ) -> Result<LlmResponse, AgentEvent> {
        let llm_hooks = self.hooks.llm_hooks.read().snapshot();
        if !llm_hooks.is_empty() {
            let mut hook_retries: u32 = 0;
            loop {
                let hook_call = crate::hooks::HookLlmCall {
                    model: active_model.to_string(),
                    session_key: context.session_key.clone(),
                    round: turns_used as usize + 1,
                };
                // Pass a clone: on fail-open paths (budget exhausted /
                // retry call failed) `response` still holds the
                // original and needs no restore.
                match crate::hooks::run_llm_post_hooks(&llm_hooks, &hook_call, response.clone())
                    .await
                {
                    crate::hooks::PostLlmOutcome::Allow(final_resp) => {
                        response = final_resp;
                        break;
                    }
                    crate::hooks::PostLlmOutcome::Block { reason } => {
                        warn!(
                            "[AgentLoop] LLM hook blocked the response, turns_used={}: {}",
                            turns_used, reason
                        );
                        // 会话错误记录（v1 纯追加）：hook Block 终局——发
                        // 生+终局合并单行（成功响应被 hook 拒即终局，两相
                        // 同刻成立）；请求快照 + 被拒应答同构入记录。
                        super::session_error_recorder::record_hook_block(
                            &context.session_key,
                            trace_id,
                            turns_used,
                            active_model,
                            se_snapshot,
                            &reason,
                            &response,
                        );
                        return Err(AgentEvent::Done(format!(
                            "{HOOK_BLOCK_DONE_PREFIX}{} — A registered LLM hook terminated this round. Inform the user.",
                            reason
                        )));
                    }
                    crate::hooks::PostLlmOutcome::Retry { reason } => {
                        if hook_retries >= crate::hooks::MAX_LLM_HOOK_RETRIES {
                            warn!(
                                "[AgentLoop] LLM hook retry budget exhausted ({}), allowing the previous response",
                                crate::hooks::MAX_LLM_HOOK_RETRIES
                            );
                            break;
                        }
                        hook_retries += 1;
                        // Regenerate: rebuild messages (the first
                        // attempt's were moved into the call), append
                        // the hook feedback, re-call under the same
                        // cancel/e-stop guard.
                        let mut r_msgs = self.build_messages(instance);
                        r_msgs.push(LlmMessage {
                            role: "system".to_string(),
                            content: format!("# Hook feedback: {}", reason),
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                            images: Vec::new(),
                        });
                        // fold the retry call's defs with
                        // the same gates/rendering as the main call —
                        // same query ⇒ same fold bytes.
                        let r_tools = self.effective_tool_defs(instance);
                        self.emit_observer_sync(crate::loop_executor::ObserverEvent::LlmRequest {
                            trace_id: trace_id.to_string(),
                            round: turns_used + 1,
                            model: active_model.to_string(),
                            messages_count: r_msgs.len(),
                            tools_count: r_tools.len(),
                            messages: observer_msg_values(&r_msgs),
                            tools: r_tools
                                .iter()
                                .filter_map(|t| serde_json::to_value(t).ok())
                                .collect(),
                            provider_name: String::new(),
                            api_key: String::new(),
                            api_base: String::new(),
                        })
                        .await;
                        self.emit_llm_request_started(
                            context,
                            active_model,
                            r_msgs.len(),
                            r_tools.len(),
                            turns_used + 1,
                        );
                        let mut r_estop_rx = self.security.subscribe();
                        // ②A：hook 重呼同样包超时（cancel/estop 臂不
                        // 变，仍可打断超时等待）。
                        let r = tokio::select! {
                            res = self.chat_call_escalating(
                                self.current_provider_call_timeout_secs_override(Some(active_model)),
                                active_provider,
                                active_model,
                                r_msgs,
                                Some(chat_opts.clone()),
                                r_tools,
                                &context.session_key,
                            ) => res,
                            _ = cancel_token.cancelled() => {
                                info!("[AgentLoop] Hook retry call cancelled, turns_used={}", turns_used);
                                // sink 补帧（BUG-20261107-026：此前两臂都缺
                                // ——chat future 被 drop 时包装器 Err 臂不跑，
                                // 首呼/凭据卡臂补了、这里漏了，同款纪律）。
                                if let Some(sink) = &stream_sink {
                                    sink.error(CANCEL_SINK_MSG);
                                }
                                return Err(AgentEvent::Done(CANCEL_DONE_MSG.to_string()));
                            }
                            _ = Self::wait_estop_engaged(r_estop_rx.as_mut()) => {
                                info!(
                                    "[AgentLoop] E-stop engaged during hook retry call, turns_used={}",
                                    turns_used
                                );
                                if let Some(sink) = &stream_sink {
                                    sink.error(ESTOP_SINK_MSG);
                                }
                                return Err(AgentEvent::Done(ESTOP_DONE_MSG.to_string()));
                            }
                        };
                        match r {
                            Ok(resp) => {
                                info!(
                                    "[AgentLoop] Hook retry {} succeeded, re-checking response",
                                    hook_retries
                                );
                                response = resp;
                                continue;
                            }
                            Err(e) => {
                                // Fail-open: keep the response the hook
                                // rejected — a failed re-call must not
                                // lose the round's only answer.
                                warn!(
                                    "[AgentLoop] Hook retry call failed, keeping previous response: {}",
                                    e
                                );
                                break;
                            }
                        }
                    }
                }
            }
        }
        Ok(response)
    }
}

// ---------------------------------------------------------------------------
// 自由函数归位（c 自 loop.rs 根搬迁；仅增 pub(crate) 可见性标注）
// ---------------------------------------------------------------------------

/// （多模态 ③）：provider 4xx 兜底——请求带图且本轮调用最终失败时，
/// 把逃生通道（probe 实测 / vision=no）附加到**用户可见**错误文案。措辞条件
/// 化（"若该错误与图像输入有关"），对无关失败（网络超时等）不误导；历史、
/// request_log 与 observer 事件里的原始错误保持干净（不带提示）。
fn append_vision_fallback_hint(err_text: String, request_had_images: bool) -> String {
    if !request_had_images {
        return err_text;
    }
    format!(
        "{}\n[提示: 本次请求携带了图片。若该错误与图像输入有关（如模型不支持视觉），\
         可运行 `model probe <模型名>` 实测视觉能力，或在 config.json 对应模型条目\
         设置 \"vision\": \"no\" 后重试。]",
        err_text
    )
}

/// Forbidden 类错误的用户面提示选择（2026-11-24 用户事故批）。会话级
/// 封禁（[`nemesis_utils::llm_error_class::is_session_scoped_block`] 命中
/// ）与普通 403 必须区分：前者封的是上游会话身份——删除本轮/重发/改
/// 内容都解不开，提示直接给可行动出路（换会话身份）；后者换内容可解。
/// 词表黑名单制非穷举，单一真相源在 [`nemesis_utils::llm_error_class`]。
pub(crate) fn forbidden_user_hint(err: &str) -> &'static str {
    if nemesis_utils::llm_error_class::is_session_scoped_block(err) {
        "上游拒绝访问（403）：该会话已被上游安全策略封禁（会话级），删除本轮或重发都无法解除，请新建会话（或清空当前会话）后继续"
    } else {
        "上游拒绝访问（403）：多为内容风控/权限/区域限制，重试无意义，已停止重试"
    }
}
