//! fresh-store-per-call 执行器（经宿主壳 DLL 的句柄 ABI）。
//!
//! 每次 execute / observe 都从全新 Store 开始（fuel/内存/表计数/宿主调用
//! 预算全部按帧重置；组件级状态跨帧留存只能写自己的 data 目录）。墙钟
//! 双闸：壳内 epoch/fuel 预算（归并 TIMEOUT 状态码）+ 外层 tokio timeout
//!（超长宿主调用兜底；超时后阻塞线程继续跑完，信号量持有到完成——防
//! zombie 实例挤爆 max_instances）。
//!
//! env 契约：每次调用 `Box::into_raw(Box<CallCaps>)` 作 env 传入壳；
//! 壳回调首参原样透传；`call_export`（一次性）+ `store_drop` 完成后
//! `Box::from_raw` 回收——回调只在 call_export 期间运行，时序封闭。

use std::sync::Arc;
use std::time::Duration;

use crate::bindings::{self, ToolMetadata};
use crate::error::PluginError;
use crate::host_impl::{
    CallCaps, ConfigWriter, FrameBudget, HostToolInvoker, InstanceConfig, LlmInvoker,
    PluginLogBuffer, SecretResolver, SecretWriter,
};
use crate::limits::{InstanceGate, PluginLimits, PolicyPoint};
use crate::loader::HostDll;
use crate::manifest::PluginKind;

/// 一次调用的能力授予帧（async 侧构建，move 进阻塞线程）。
pub(crate) struct CallFrame {
    pub(crate) observer_frame: bool,
    pub(crate) slug: String,
    pub(crate) kind: PluginKind,
    /// 本插件生效限制表（全局上限 ∧ manifest 收紧；壳侧 store 的
    /// fuel/内存/帧预算/超时全部取自这里——执行路径的统一定义）。
    pub(crate) limits: PluginLimits,
    pub(crate) logs: Arc<PluginLogBuffer>,
    pub(crate) config: Arc<InstanceConfig>,
    pub(crate) secrets: Arc<dyn SecretResolver>,
    pub(crate) workspace_root: std::path::PathBuf,
    pub(crate) egress: Arc<crate::egress::EgressPolicy>,
    pub(crate) invoker: Option<Arc<dyn HostToolInvoker>>,
    /// 杂务 LLM 补全面（policy 帧授权 + panel 帧双闸授权
    /// `[permissions] x-llm` × 总闸 `panel_llm_enabled`；None = 未装配恒
    /// unavailable）。授予裁决集中在 registry::build_frame。
    pub(crate) llm: Option<Arc<dyn LlmInvoker>>,
    /// 凭据写回面（仅 Panel 帧授予；None = 未授予恒 unavailable，
    /// 自持写通道批）。授予裁决集中在 registry::build_frame。
    pub(crate) secret_write: Option<Arc<dyn SecretWriter>>,
    /// 实例配置写回面（仅 Panel 帧授予；同上）。
    pub(crate) config_write: Option<Arc<dyn ConfigWriter>>,
    pub(crate) data_dir: std::path::PathBuf,
    pub(crate) audit: Option<crate::host_impl::SharedAuditLogger>,
    pub(crate) session_key: String,
    /// 发起实例嵌套深度（execute_tool 从 ExecContext 灌入；其余帧路径
    /// 恒 0 = 顶层语义）。
    pub(crate) invocation_depth: usize,
}

/// 工具执行入参上下文（桥层注入）。
#[derive(Debug, Clone, Default)]
pub struct ExecContext {
    /// 发起会话键（空 = 无会话上下文）。
    pub session_key: String,
    /// 本次调用 ID。
    pub call_id: String,
    /// 发起实例的 sub-agent 嵌套深度（桥层注入；guest 内 tool-invoke 的
    /// dispatch 携带它判定 depth-aware 工具——spawn 的 max_depth 闸。
    /// 缺省 0 = 顶层语义；不透传 = 深度闸被 guest 中转绕过）。
    pub invocation_depth: usize,
}

/// 工具执行结果。
#[derive(Debug, Clone)]
pub struct ExecOutput {
    /// 回给 LLM 的文本。
    pub content: String,
    /// 业务失败标记（guest 语义；非 trap）。
    pub is_error: bool,
}

/// 一次壳调用会话（env 生命周期管理；Drop 兜底回收 CallCaps）。
struct CallSession {
    store: u64,
    env: *mut std::os::raw::c_void,
    host: Arc<HostDll>,
}

impl CallSession {
    fn new(host: &Arc<HostDll>, component: u64, frame: &CallFrame) -> Result<Self, PluginError> {
        let caps = Box::new(CallCaps {
            slug: frame.slug.clone(),
            kind: frame.kind,
            observer_frame: frame.observer_frame,
            frame: FrameBudget::new(frame.limits.host_call_budget),
            logs: frame.logs.clone(),
            limits: frame.limits.clone(),
            config: frame.config.clone(),
            secrets: frame.secrets.clone(),
            workspace_root: frame.workspace_root.clone(),
            egress: frame.egress.clone(),
            invoker: frame.invoker.clone(),
            llm: frame.llm.clone(),
            secret_write: frame.secret_write.clone(),
            config_write: frame.config_write.clone(),
            tokio_handle: tokio::runtime::Handle::try_current().ok(),
            audit: frame.audit.clone(),
            session_key: frame.session_key.clone(),
            invocation_depth: frame.invocation_depth,
        });
        let env = Box::into_raw(caps) as *mut std::os::raw::c_void;
        match host.store_new(
            component,
            &frame.data_dir,
            frame.limits.memory_bytes,
            frame.limits.table_elements,
            frame.limits.fuel,
            frame.limits.timeout_ms,
            env,
        ) {
            Ok(store) => Ok(Self {
                store,
                env,
                host: host.clone(),
            }),
            Err(e) => {
                // store_new 失败：壳未接管 env，就地回收。
                drop(unsafe { Box::from_raw(env as *mut CallCaps) });
                Err(e)
            }
        }
    }

    fn call(&self, name: &str, args_json: &str, timeout_ms: u64) -> Result<String, PluginError> {
        self.host
            .call_export(self.store, name, args_json, timeout_ms)
    }
}

impl Drop for CallSession {
    fn drop(&mut self) {
        // 一次性语义：call_export 已消耗 store 时为容忍的 no-op；env 回收
        // 必须在 store_drop 之后（store 仍存活时壳可能触发回调）。
        self.host.store_drop(self.store);
        drop(unsafe { Box::from_raw(self.env as *mut CallCaps) });
    }
}

/// 执行器（PluginManager 内聚持有）。
pub(crate) struct PluginRuntime {
    pub(crate) host: Arc<HostDll>,
    pub(crate) gate: InstanceGate,
}

impl PluginRuntime {
    pub(crate) fn new(
        limits: PluginLimits,
        cache_root: Option<&std::path::Path>,
    ) -> Result<Self, PluginError> {
        let host = HostDll::open()?;
        Self::with_host(limits, cache_root, host)
    }

    /// 定点宿主构建（闸获准路径——验签对象即装载对象；host 来自
    /// `loader::open_at`，绕过自动选路与进程缓存）。
    pub(crate) fn with_host(
        limits: PluginLimits,
        cache_root: Option<&std::path::Path>,
        host: Arc<HostDll>,
    ) -> Result<Self, PluginError> {
        host.engine_init(cache_root)?;
        Ok(Self {
            host,
            gate: InstanceGate::new(limits.max_instances),
        })
    }

    /// 用宿主壳编译一段 wasm 组件字节（句柄；0 = 无效）。
    pub(crate) fn compile_component(&self, wasm_bytes: &[u8]) -> Result<u64, PluginError> {
        self.host.component_new(wasm_bytes)
    }

    /// BUG-20261119-185：编译的 async 安全形态——卸载到 blocking 线程池。
    ///
    /// `nvwa_component_new` → wasmtime `Component::new` 是**即时全量编译**
    /// （Cranelift 本机码生成，重 CPU：常规插件百 ms 级，漏斗载荷上限
    /// 64MiB → 最坏数十秒级），且**无 fuel/epoch/墙钟预算**（预算闸都在
    /// store 调用层）。install 漏斗两条 async 路径（install_core / load_one
    /// ← gateway 启动 load_all）不得在 tokio worker 上 inline 跑——与
    /// `run_call` 同纪律：guest 调用有三重预算封顶尚且 spawn_blocking，
    /// 零预算的编译更不可 inline。
    pub(crate) async fn compile_component_async(
        &self,
        wasm_bytes: Vec<u8>,
    ) -> Result<u64, PluginError> {
        let host = Arc::clone(&self.host);
        tokio::task::spawn_blocking(move || host.component_new(&wasm_bytes))
            .await
            .map_err(|e| PluginError::Trap(format!("join: {e}")))?
    }

    /// 一次壳调用的公共骨架（gate 许可 + env 会话 + 外层墙钟兜底）。
    /// `timeout_ms` = 本次调用墙钟（工具路径取 `limits.timeout_ms`；policy
    /// 路径按点推导——见 `PluginLimits::policy_call_timeout_ms`）。
    async fn run_call<T, F>(
        &self,
        comp: u64,
        frame: CallFrame,
        timeout_ms: u64,
        f: F,
    ) -> Result<T, PluginError>
    where
        F: FnOnce(&CallSession) -> Result<T, PluginError> + Send + 'static,
        T: Send + 'static,
    {
        let permit = self.gate.try_acquire()?;
        let host = self.host.clone();
        let handle = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let session = CallSession::new(&host, comp, &frame)?;
            f(&session)
        });
        tokio::time::timeout(Duration::from_millis(timeout_ms), handle)
            .await
            .map_err(|_| PluginError::Timeout { ms: timeout_ms })?
            .map_err(|e| PluginError::Trap(format!("join: {e}")))?
        // 已知边界（交付审查，形态不变）：外层超时返回后
        // spawn_blocking 闭包继续跑到 guest 自行结束（permit 随闭包释放）
        // ——epoch 闸只约束 wasm 执行，宿主调用（http-egress/tool-invoke）
        // 不受 epoch/fuel 约束，恶意插件可用「帧预算 × 无界宿主调用时长」
        // 把并发实例槽钉住。触发前提是插件已过签名/审批闸，属可用性面非
        // 安全面；v1 不做，见交付报告已知边界。
    }

    /// 安装期对账：探针 get-metadata（fresh-store + 全限制照常）。
    pub(crate) async fn probe_metadata(
        &self,
        comp: u64,
        mut frame: CallFrame,
    ) -> Result<ToolMetadata, PluginError> {
        frame.observer_frame = false;
        frame.kind = PluginKind::Tool;
        frame.invoker = None;
        frame.secret_write = None;
        frame.config_write = None;
        let timeout_ms = frame.limits.timeout_ms;
        self.run_call(comp, frame, timeout_ms, move |session| {
            let out = session.call("get-metadata", "{}", timeout_ms)?;
            bindings::parse_get_metadata(&out).map_err(|he| {
                PluginError::MetadataMismatch(format!("get-metadata host-error: {he:?}"))
            })
        })
        .await
    }

    /// 执行一次工具调用。
    pub(crate) async fn execute_tool(
        &self,
        comp: u64,
        mut frame: CallFrame,
        args_json: String,
        exec_ctx: ExecContext,
    ) -> Result<ExecOutput, PluginError> {
        frame.session_key = exec_ctx.session_key.clone();
        frame.invocation_depth = exec_ctx.invocation_depth;
        let timeout_ms = frame.limits.timeout_ms;
        let workspace_root = frame.workspace_root.to_string_lossy().to_string();
        self.run_call(comp, frame, timeout_ms, move |session| {
            let input = serde_json::json!({
                "args-json": args_json,
                "context": {
                    "workspace-root": workspace_root,
                    "session-key": exec_ctx.session_key,
                    "call-id": exec_ctx.call_id,
                }
            })
            .to_string();
            let out = session.call("execute", &input, timeout_ms)?;
            match bindings::parse_execute(&out)
                .map_err(|he| PluginError::Trap(format!("execute decode: {he}")))?
            {
                Ok((content, is_error)) => Ok(ExecOutput { content, is_error }),
                // guest 显式返回 host-error（设计上只发生在非预期形态）；
                // 归约为业务错误文本回灌（is_error=true，非 trap）。
                Err(he) => Ok(ExecOutput {
                    content: format!("Tool error: plugin returned host-error: {he:?}"),
                    is_error: true,
                }),
            }
        })
        .await
    }

    /// 投递一条观察者事件（fresh-store-per-event）。
    pub(crate) async fn call_observe(
        &self,
        comp: u64,
        mut frame: CallFrame,
        event_json: String,
    ) -> Result<(), PluginError> {
        frame.observer_frame = true;
        frame.kind = PluginKind::Observer;
        frame.invoker = None;
        frame.secret_write = None;
        frame.config_write = None;
        let timeout_ms = frame.limits.timeout_ms;
        self.run_call(comp, frame, timeout_ms, move |session| {
            let out = session.call("observe", &event_json, timeout_ms)?;
            bindings::parse_observe(&out)
                .map_err(|he| PluginError::Trap(format!("observe decode: {he}")))?
                .map_err(|he| PluginError::Trap(format!("observe host-error: {he:?}")))
        })
        .await
    }

    /// 安装期对账：探针 get-policy-metadata（policy 组件；fresh-store）。
    pub(crate) async fn probe_policy_metadata(
        &self,
        comp: u64,
        mut frame: CallFrame,
    ) -> Result<crate::bindings::PolicyMetadata, PluginError> {
        frame.observer_frame = false;
        frame.kind = PluginKind::Policy;
        frame.invoker = None;
        frame.llm = None;
        frame.secret_write = None;
        frame.config_write = None;
        // 探针与 validation 同口径紧超时（纯自报元数据，不该耗时长）。
        let timeout_ms = frame.limits.policy_call_timeout_ms(PolicyPoint::Validation);
        self.run_call(comp, frame, timeout_ms, move |session| {
            let out = session.call("get-policy-metadata", "{}", timeout_ms)?;
            bindings::parse_policy_metadata(&out).map_err(|he| {
                PluginError::MetadataMismatch(format!("get-policy-metadata host-error: {he:?}"))
            })
        })
        .await
    }

    /// 调用一次循环策略点（JSON 进出；墙钟按点推导）。
    pub(crate) async fn call_policy(
        &self,
        comp: u64,
        mut frame: CallFrame,
        point: PolicyPoint,
        input_json: String,
    ) -> Result<String, PluginError> {
        frame.observer_frame = false;
        frame.kind = PluginKind::Policy;
        frame.session_key = extract_session_key(&input_json);
        let timeout_ms = frame.limits.policy_call_timeout_ms(point);
        // 帧内 timeout 同步为点预算——壳内 epoch deadline 吃本字段
        //（BUG-20261212-094，细节见 docs/BUG_FIX）。
        frame.limits.timeout_ms = timeout_ms;
        let name = point.export_name();
        self.run_call(comp, frame, timeout_ms, move |session| {
            let out = session.call(name, &input_json, timeout_ms)?;
            // 三策略点同形 result<json-string, host-error>；ok payload 必须
            // 是字符串（guest 回的裁决 JSON 串）。
            match bindings::parse_json_string_result(&out)
                .map_err(|he| PluginError::Trap(format!("{name} decode: {he}")))?
            {
                Ok(verdict_json) => Ok(verdict_json),
                Err(he) => Err(PluginError::Trap(format!("{name} host-error: {he}"))),
            }
        })
        .await
    }

    /// 调用一次面板命令（ui.handle-ui-command；JSON 进出，墙钟同通用上限）。
    ///
    /// 帧纪律：非观察者帧（guest 动作要经 invoker 走 tool-invoke 全闸）；
    /// llm 只在 build_frame 双闸授予时在场（manifest `x-llm` × 宿主总闸
    /// `panel_llm_enabled`，决策 C——授予裁决在供给面单一收口，
    /// 这里不二次改写；未授予 = None 恒 unavailable）；session key 从入参
    /// 投影抽取（审计 user 字段，策略点同源）。
    pub(crate) async fn call_ui(
        &self,
        comp: u64,
        mut frame: CallFrame,
        input_json: String,
    ) -> Result<String, PluginError> {
        frame.observer_frame = false;
        frame.kind = PluginKind::Panel;
        frame.session_key = extract_session_key(&input_json);
        let timeout_ms = frame.limits.timeout_ms;
        let name = "handle-ui-command";
        self.run_call(comp, frame, timeout_ms, move |session| {
            let out = session.call(name, &input_json, timeout_ms)?;
            // 与策略点同形 result<json-string, host-error>；业务失败走
            // 出参 {"error":...} 形态（guest 约定），host-error 走宿主错误面。
            match bindings::parse_json_string_result(&out)
                .map_err(|he| PluginError::Trap(format!("{name} decode: {he}")))?
            {
                Ok(reply_json) => Ok(reply_json),
                Err(he) => Err(PluginError::Trap(format!("{name} host-error: {he}"))),
            }
        })
        .await
    }

    /// 安装期对账：探针 get-step-metadata（flow-step 组件；fresh-store）。
    pub(crate) async fn probe_step_metadata(
        &self,
        comp: u64,
        mut frame: CallFrame,
    ) -> Result<crate::bindings::StepMetadata, PluginError> {
        frame.observer_frame = false;
        frame.kind = PluginKind::FlowStep;
        frame.invoker = None;
        frame.llm = None;
        frame.secret_write = None;
        frame.config_write = None;
        // 探针与 validation 同口径紧超时（纯自报元数据，不该耗时长）。
        let timeout_ms = frame.limits.policy_call_timeout_ms(PolicyPoint::Validation);
        self.run_call(comp, frame, timeout_ms, move |session| {
            let out = session.call("get-step-metadata", "{}", timeout_ms)?;
            bindings::parse_step_metadata(&out).map_err(|he| {
                PluginError::MetadataMismatch(format!("get-step-metadata host-error: {he:?}"))
            })
        })
        .await
    }

    /// 投递一次 flow 步骤执行（flow-step.run-step；JSON 进出，墙钟同通用上限）。
    ///
    /// 帧纪律：非观察者帧；llm / secret-write / config-write **构造期即
    /// None**（组合 world 批收紧：kind=panel 的组合插件经 build_frame 按
    /// manifest 拿到写面授予——flow-step 帧必须显式剥离，否则组合插件的
    /// 步骤帧会带写通道，绕过「写通道只 panel 帧授予」纪律。v1 边界：
    /// flow-step 帧不开 llm-complete，要 LLM 的编排用 agent_fixloop）；
    /// session key 从入参投影抽取（flow 实例键，审计 user 字段，策略点同源）。
    /// 幂等/重试防重责任在 guest：宿主每 tick 重投 run-step，
    /// 入参带 attempts 计数；运行期无审批卡，闸门全在安装期漏斗。
    pub(crate) async fn call_flow_step(
        &self,
        comp: u64,
        mut frame: CallFrame,
        input_json: String,
    ) -> Result<String, PluginError> {
        frame.observer_frame = false;
        frame.kind = PluginKind::FlowStep;
        frame.llm = None;
        frame.secret_write = None;
        frame.config_write = None;
        frame.session_key = extract_session_key(&input_json);
        let timeout_ms = frame.limits.timeout_ms;
        let name = "run-step";
        self.run_call(comp, frame, timeout_ms, move |session| {
            let out = session.call(name, &input_json, timeout_ms)?;
            // 与策略点同形 result<json-string, host-error>；出参 = guest 状态
            // 投影 JSON（status 词表由 flow 引擎消费），host-error 走宿主错误面。
            match bindings::parse_json_string_result(&out)
                .map_err(|he| PluginError::Trap(format!("{name} decode: {he}")))?
            {
                Ok(status_json) => Ok(status_json),
                Err(he) => Err(PluginError::Trap(format!("{name} host-error: {he}"))),
            }
        })
        .await
    }
}

/// 从策略投影 JSON 抽 session_key（审计 user 字段；无键 = 空串）。
pub(crate) fn extract_session_key(input_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(input_json)
        .ok()
        .and_then(|v| {
            v.get("session_key")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
