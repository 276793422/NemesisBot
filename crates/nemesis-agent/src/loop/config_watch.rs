//! 配置热载与访问器：set_config_path/config_generation 世代读/
//! check_config_reload、refresh_active_tier、current_* 访问器族、tier/mode/set_mode_with_event、set_provider_and_model、SmallModelSlot/小模型槽、 标题生成、诊断回灌。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
//! （2026-11-03）：current_* 家族从「每读者独立直读盘」收敛为「持代引用」
//! ——读者取 `config_generation()` 的 Arc 快照（零 stat、零发布、代内恒一致），
//! 发布点唯一三处（`set_config_path` 绑定强制 / round start
//! `check_config_reload` 内容闸 / 模型切换 `refresh_active_tier` 对账）。
//! 机制与刻意偏差见 `loop/config_gen.rs` 模块文档。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// 小模型槽位——provider 与其模型名绑在一起换，避免两者失配。
/// `source_ref` = config `agents.small_model` 键原文（trim 后）——热换
/// 比对基准（别名解析后的 `name` 与键原文不同形，比对必须用原文）。
#[derive(Clone)]
pub(crate) struct SmallModelSlot {
    provider: Arc<dyn LlmProvider>,
    name: String,
    source_ref: String,
}

/// 自动标题的输入上限（首条 user 消息截断，计划原文 ≤500 字）。
pub(crate) const E7_TITLE_INPUT_MAX_CHARS: usize = 500;
/// 自动标题的长度上限（计划原文 ≤24 字）。
pub(crate) const E7_TITLE_MAX_CHARS: usize = 24;

/// 一次性 LLM 标题生成（无工具、非流式）。失败/超时/空输出 → None（
/// 调用方诚实跳过，下轮回复再试）。提示文本统一定义：
/// `prompt::render_title_prompt`（格式约束 + 双向删减规则 + 数据非指令
/// 防护）；清洗兜底仍由 [`sanitize_generated_title`] 负责。调用走杂务
/// 旁路护栏（`bypass_llm`：限 token + 超时 + 空输出校验 + 重试版护栏
/// ——空输出/瞬态失败同窗口重试一次，采样抖动兜底）。S8：成功路径落
/// aux 账本行（`aux_kind="title"`，session_key 如实携带；data_store/
/// session_key 为 None = 不落账，CLI 形态）。
pub(crate) async fn generate_title_from_first_message(
    provider: &dyn LlmProvider,
    model: &str,
    first_user: &str,
    data_store: Option<&std::sync::Arc<nemesis_data::DataStore>>,
    session_key: Option<&str>,
) -> Option<String> {
    let prompt = crate::prompt::render_title_prompt(first_user, E7_TITLE_MAX_CHARS);
    let ledger = AuxLedger {
        aux_kind: "title",
        model,
        session_key,
        data_store,
    };
    let content =
        guarded_llm_call_retrying_ledgered("auto-title", AUX_TITLE_TIMEOUT, ledger, || {
            let prompt = prompt.clone();
            async move {
                provider
                    .chat(
                        model,
                        vec![LlmMessage {
                            role: "user".to_string(),
                            content: prompt,
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                            images: Vec::new(),
                        }],
                        Some(aux_chat_options(AUX_TITLE_MAX_TOKENS)),
                        Vec::new(),
                    )
                    .await
                    .map(|r| AuxOutcome {
                        content: r.content,
                        usage: r.usage,
                    })
            }
        })
        .await
        .ok()?;
    sanitize_generated_title(&content)
}

/// 标题清洗——取首行、剥首尾引号/反引号/空白、截到 [`_TITLE_MAX_CHARS`]
/// 字符（char 边界安全，CJK 不劈半）。清洗后为空 → None。
pub(crate) fn sanitize_generated_title(raw: &str) -> Option<String> {
    let first_line = raw.lines().next().unwrap_or("").trim();
    let unquoted = first_line.trim_matches(|c| {
        matches!(
            c,
            '"' | '\'' | '`' | '\u{201c}' | '\u{201d}' | '\u{300c}' | '\u{300d}'
        )
    });
    let cleaned = unquoted.trim();
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.chars().take(E7_TITLE_MAX_CHARS).collect())
}

/// 会话级已采集文档登记——诊断跨文件聚合 + stale
/// 过滤的状态面。键 = session_key（会话隔离：不同会话互不可见，杜绝跨
/// 会话/跨请求泄漏）；值 = 有序 (path → 诊断采集时的 mtime 锚点)，插入
/// 序 = 首次采集序（重采集移到尾部，cap 淘汰最旧）。纯内存不落盘，
/// 生命周期 = 所属 AgentLoop 实例（实例销毁随之消失，无跨实例共享）。
#[derive(Default)]
#[cfg_attr(not(feature = "lsp"), allow(dead_code))]
pub(crate) struct DiagnosticsTouchRegistry {
    /// (最近 record 时刻, 锚点表)。Instant 用于会话 cap 淘汰最旧**活跃**
    /// 会话（LRU）——旧实现 `keys().next()` 是 RandomState 随机序，可把
    /// 刚活跃会话的登记逐掉（注释承诺「旧会话条目」与实现不符）。
    sessions: std::collections::HashMap<
        String,
        (
            std::time::Instant,
            Vec<(std::path::PathBuf, std::time::SystemTime)>,
        ),
    >,
}

#[cfg_attr(not(feature = "lsp"), allow(dead_code))]
impl DiagnosticsTouchRegistry {
    /// 单会话登记上限（长会话无界写文件防护；超限淘汰最旧登记）。
    const MAX_FILES_PER_SESSION: usize = 64;
    /// 会话数上限（长寿 loop 跨多会话累积防护；超限淘汰一个旧会话条目）。
    const MAX_SESSIONS: usize = 16;

    /// 某会话的登记快照（保序克隆；未登记会话 = 空表）。
    pub(crate) fn snapshot_session(
        &self,
        session_key: &str,
    ) -> Vec<(std::path::PathBuf, std::time::SystemTime)> {
        self.sessions
            .get(session_key)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    /// 回写本轮采集锚点（upsert：已登记文件刷新锚点并移到尾部 = 最近
    /// 采集序；未登记文件追加）。双 cap 收口；会话 cap 逐出按最近
    /// record 时刻最旧者（平局回字典序保确定）。
    pub(crate) fn record_anchors(
        &mut self,
        session_key: &str,
        anchors: &[(std::path::PathBuf, std::time::SystemTime)],
    ) {
        if anchors.is_empty() {
            return;
        }
        if !self.sessions.contains_key(session_key) && self.sessions.len() >= Self::MAX_SESSIONS {
            // 淘汰最旧会话（LRU：last_touch 最小；平局取字典序最小键，
            // min_by_key 前先按键排序语义——复合序显式给出）。
            if let Some(k) = self
                .sessions
                .iter()
                .min_by_key(|(k, (t, _))| (*t, (*k).clone()))
                .map(|(k, _)| k.clone())
            {
                self.sessions.remove(&k);
            }
        }
        let entry = self
            .sessions
            .entry(session_key.to_string())
            .or_insert_with(|| (std::time::Instant::now(), Vec::new()));
        entry.0 = std::time::Instant::now();
        for (path, mtime) in anchors {
            entry.1.retain(|(p, _)| p != path);
            entry.1.push((path.clone(), *mtime));
        }
        let overflow = entry.1.len().saturating_sub(Self::MAX_FILES_PER_SESSION);
        if overflow > 0 {
            entry.1.drain(0..overflow);
        }
    }
}

/// stale 判定——文件当前 mtime 与诊断采集时的登记锚点不一致（或
/// stat 失败）= 诊断早于最后一次写入 → 丢弃。mtime 粒度极粗的文件系统
/// （FAT 2s）理论上存在同 tick 假新鲜窗口——best-effort 竞速防护，取
/// 计划首选 mtime 路线（内容 hash 需整文件读，热路径上不划算）。
#[cfg_attr(not(feature = "lsp"), allow(dead_code))]
fn diag_is_fresh(path: &std::path::Path, collected_at: std::time::SystemTime) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| t == collected_at)
        .unwrap_or(false)
}

/// 从工具 args 提取诊断回灌目标路径（保序去重）。
/// - `multiedit`：`edits[].path`（同文件多条编辑去重，保首次出现序）。
/// - 其余（write_file/edit_file，含 edit_file action=append——2026-11-06
///   append_file 并入）：顶层 `path` 单文件。
///
/// path 缺失/形态不符 → 空表（调用方诚实跳过回灌）。纯函数，不碰 IO。
#[cfg_attr(not(feature = "lsp"), allow(dead_code))]
pub(crate) fn extract_diag_feedback_paths(
    tool_name: &str,
    args: &serde_json::Value,
) -> Vec<String> {
    if tool_name == "multiedit" {
        let mut out: Vec<String> = Vec::new();
        if let Some(arr) = args.get("edits").and_then(|v| v.as_array()) {
            for e in arr {
                if let Some(p) = e.get("path").and_then(|v| v.as_str())
                    && !out.iter().any(|x| x == p)
                {
                    out.push(p.to_string());
                }
            }
        }
        out
    } else {
        args.get("path")
            .and_then(|v| v.as_str())
            .map(|p| vec![p.to_string()])
            .unwrap_or_default()
    }
}

impl AgentLoop {
    /// Switch the active model by alias (resolved via `config.models`) or literal
    /// model id. Returns the resolved model id. Unknown aliases are used as-is.
    /// ⚠️ 2026-11-25：`/model` slash 切换臂已暂时停用（只换名字不重建
    /// provider，跨端点静默发错门）——本函数保留为 loop pub API（测试/
    /// replay 直用；根治时作为主模型 resolver 注入形态的落点）。
    pub fn set_active_model(&self, alias_or_model: &str) -> String {
        let model = self
            .config
            .models
            .get(alias_or_model)
            .cloned()
            .unwrap_or_else(|| alias_or_model.to_string());
        *self.active_model.write() = model.clone();
        info!(
            "[AgentLoop] Active model set to {} (via '{}')",
            model, alias_or_model
        );
        // a: re-resolve capability tier for the new model.
        self.refresh_active_tier();
        model
    }

    /// Available model aliases (from config.models)。`/model` 无参别名表
    /// 已随切换臂停用（2026-11-25）——保留 pub API（排序纪律见
    /// BUG-20261117-052；直测面继续覆盖）。
    pub fn model_aliases(&self) -> Vec<String> {
        let mut aliases: Vec<String> = self.config.models.keys().cloned().collect();
        aliases.sort();
        aliases
    }
    /// 装配小模型杂务通道（工厂从 `agents.small_model` 解析后调用；
    /// 重复调用覆盖前值）。传 `None` 显式清除（= 回退主模型）。
    /// 本形态的比对基准（source_ref）回落 = 解析名 `name`——测试与
    /// 简单场景（无别名，name 即引用名）自洽；生产装配走
    /// [`Self::set_small_model_with_ref`] 携带键原文。
    pub fn set_small_model(&self, provider: Option<(Arc<dyn LlmProvider>, String)>) {
        *self.small_model.write() = provider.map(|(p, name)| SmallModelSlot {
            provider: p,
            source_ref: name.clone(),
            name,
        });
    }

    /// [`Self::set_small_model`] 的带比对基准形态（生产装配点用）：
    /// `source_ref` = config `agents.small_model` 键原文（trim 后），
    /// 供 [`Self::sync_small_model_slot`] 热换比对（别名场景 name ≠ ref）。
    pub fn set_small_model_with_ref(
        &self,
        provider: Option<(Arc<dyn LlmProvider>, String)>,
        source_ref: &str,
    ) {
        *self.small_model.write() = provider.map(|(p, name)| SmallModelSlot {
            provider: p,
            source_ref: source_ref.to_string(),
            name,
        });
    }

    /// （2026-11-20 C2 热生效语义）：小模型槽热换 resolver 注入。
    /// bot 层装配期在 `Arc<AgentLoop>` 定型后调用（捕获 workspace；
    /// provider 构造细节——`resolve_model_config` → `create_provider` →
    /// `ProviderAdapter`——不过 crate 边界）。注入后每次 config 新代发布
    /// （`check_config_reload` 内容闸）由 [`Self::sync_small_model_slot`]
    /// 比对热换；不注入 = 装配期形态冻结（旧语义，测试/headless 自洽）。
    pub fn set_small_model_resolver(
        &self,
        f: std::sync::Arc<
            dyn Fn(&nemesis_config::Config, &str) -> Option<(Arc<dyn LlmProvider>, String)>
                + Send
                + Sync,
        >,
    ) {
        *self.small_model_resolver.write() = Some(f);
    }

    /// codemode sync 同款热生效联动（C2）：config 新代发布时比对
    /// `agents.small_model` 键现值与槽 `source_ref`——变化才动槽：
    /// - 键删除/清空 → 清槽（杂务回落主模型）；
    /// - 键变化 → resolver 现构造换槽（provider+name 绑定换，杜绝失配）；
    /// - resolver 返回 None（解析/构造失败）→ **保留旧槽** + warn（可用性
    ///   优先：坏配置不把好槽打掉，下轮新代发布重试）。
    ///
    /// 未注入 resolver / 无代 / 键未变 = 原样返回（零成本）。
    ///
    /// 诚实边界：键原文相同但 model_list 条目内容改了（改 api_base/key）
    /// 不触发重建——比对基准是键原文非条目内容；改条目内容需重启（或换
    /// 键值触发）。与 codemode sync（只比开关）同一粒度立场。
    fn sync_small_model_slot(&self) {
        let resolver = self.small_model_resolver.read().clone();
        let Some(resolver) = resolver else {
            return; // 未注入（headless/测试）——装配期形态冻结
        };
        let Some(v) = self.config_generation() else {
            return; // 无代（standalone / 绑定后发布失败）
        };
        let fresh_ref = v
            .get("agents")
            .and_then(|a| a.get("small_model"))
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let current_ref = self
            .small_model
            .read()
            .as_ref()
            .map(|s| s.source_ref.clone());
        if fresh_ref == current_ref {
            return; // 未变（含双 None：未配置且槽空）
        }
        match fresh_ref {
            None => {
                // 键删除/清空 + 槽在场 → 清槽（键刚清而槽空的情况已被上面
                // 双 None 等值拦截，此处必然有旧槽可清）。
                self.set_small_model(None);
                info!(
                    "[AgentLoop] agents.small_model cleared via config reload; chores fall back to the main model"
                );
            }
            Some(new_ref) => {
                // typed Config 现构造（世代 Value 是宽松 parse 的 raw JSON，
                // 可能带类型坏值——失败 = 诚实保留旧槽，下轮重试）。
                let Ok(cfg) = serde_json::from_value::<nemesis_config::Config>(v.as_ref().clone())
                else {
                    tracing::warn!(
                        "[AgentLoop] agents.small_model '{}' hot-swap skipped: config not typable; keep previous slot",
                        new_ref
                    );
                    return;
                };
                match resolver(&cfg, &new_ref) {
                    Some((provider, name)) => {
                        info!(
                            "[AgentLoop] agents.small_model hot-swapped to '{}' (model '{}') via config reload",
                            new_ref, name
                        );
                        self.set_small_model_with_ref(Some((provider, name)), &new_ref);
                    }
                    None => {
                        tracing::warn!(
                            "[AgentLoop] agents.small_model '{}' hot-swap failed (resolve/create); keep previous slot",
                            new_ref
                        );
                    }
                }
            }
        }
    }

    /// 小模型槽位只读访问（自动标题消费；未配置 = `None`，诚实跳过
    /// ——不烧主模型 token 生成标题）。
    pub(crate) fn small_model_slot(&self) -> Option<(Arc<dyn LlmProvider>, String)> {
        self.small_model
            .read()
            .as_ref()
            .map(|s| (s.provider.clone(), s.name.clone()))
    }

    /// 手动压缩（`compact_session`）的摘要供给解析——小模型已配置则用
    /// 之；未配置（或 `prefer_small=false`）诚实回退主模型。锁序固定
    /// small_model → provider → active_model，全库唯此一处取这三把锁。
    pub(crate) fn resolve_summary_provider(
        &self,
        prefer_small: bool,
    ) -> (Arc<dyn LlmProvider>, String) {
        if prefer_small {
            if let Some(slot) = self.small_model.read().as_ref() {
                return (slot.provider.clone(), slot.name.clone());
            }
            debug!(
                "[AgentLoop] agents.small_model not configured; manual compact falls back to the main model"
            );
        }
        (
            self.provider.read().clone(),
            self.active_model.read().clone(),
        )
    }

    /// （收官-15）：杂务文本补全单一入口——`agents.small_model`
    /// 槽位优先，未配置 WARN 回主模型（槽位/主模型解析复用
    /// [`Self::resolve_summary_provider`]，锁序纪律同一处）；调用治理（墙钟
    /// 超时 + 空输出拒绝 + 单次重试 + 显式禁思考）与标题/摘要杂务同走
    /// bypass_llm 护栏。首个 nemesisbot 侧消费点 = connector monitor 语义
    /// 变化摘要（收官批）。无工具、单条 user 消息、非流式。成功路径
    /// 落 aux 账本行（`aux_kind="summary"`；无 data_store = 不落账）。
    pub async fn chore_completion(
        &self,
        label: &str,
        prompt: String,
        max_tokens: u32,
    ) -> Result<String, String> {
        self.chore_completion_ex(label, prompt, max_tokens, true)
            .await
    }

    /// [`Self::chore_completion`] 的槽位参数化变体：`prefer_small=true`
    /// 保持原语义（small 槽优先、未配置 WARN 回主模型）；`false` = 直接
    /// 主模型（目标系统评估闸 D-Q5：评估默认走全局默认模型，goal 显式
    /// `eval_model="small"` 才走杂务槽——默认主模型是设计语义不是回落，
    /// 不打回落 warn）。
    pub async fn chore_completion_ex(
        &self,
        label: &str,
        prompt: String,
        max_tokens: u32,
        prefer_small: bool,
    ) -> Result<String, String> {
        if prefer_small && self.small_model_slot().is_none() {
            tracing::warn!(
                "[chore:{label}] agents.small_model 未配置，回落主模型生成（预算 {} tokens）",
                max_tokens
            );
        }
        let (provider, model) = self.resolve_summary_provider(prefer_small);
        let ledger = AuxLedger {
            aux_kind: "summary",
            model: &model,
            session_key: None,
            data_store: self.data_store.as_ref(),
        };
        guarded_llm_call_retrying_ledgered(label, AUX_SUMMARY_TIMEOUT, ledger, || {
            let prompt = prompt.clone();
            let model = model.clone();
            let provider = provider.clone();
            async move {
                provider
                    .chat(
                        &model,
                        vec![LlmMessage {
                            role: "user".to_string(),
                            content: prompt,
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                            images: Vec::new(),
                        }],
                        Some(aux_chat_options(max_tokens)),
                        Vec::new(),
                    )
                    .await
                    .map(|r| AuxOutcome {
                        content: r.content,
                        usage: r.usage,
                    })
            }
        })
        .await
    }

    /// Swap the LLM provider and model at runtime. Takes effect immediately
    /// for the next LLM call. In-flight requests continue with the old provider.
    pub fn set_provider_and_model(&self, provider: Arc<dyn LlmProvider>, model: String) {
        *self.provider.write() = provider;
        *self.active_model.write() = model;
        tracing::info!("[AgentLoop] Provider swapped at runtime");
        // a: re-resolve capability tier for the new model.
        self.refresh_active_tier();
    }

    /// (devtool-upgrade)：`agents.doom_loop_approval` 世代快照读
    /// （模式的世代化形态——以 config.json 为准，改键下轮生效，
    /// 无需重启）。无 config_path / 无代 = `false`（安全底座方向）。
    ///
    /// ⚠ 循环干预阶梯：`check_escalation` 改走无 config 闸的
    /// 终级卡（全会话默认行为），本读取器**不再被生产消费**——键保留解析
    /// （老 config 不炸），其历史消费方 `ask_doom_loop_approval` 保留可
    /// 调用（禁止删除，见其注释块）。若未来复用卡，本读取器即闸。
    #[allow(dead_code)]
    pub(crate) fn current_doom_loop_approval(&self) -> bool {
        let Some(v) = self.config_generation() else {
            return false;
        };
        v.get("agents")
            .and_then(|a| a.get("doom_loop_approval"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
    }

    /// （profession-capability-evolution）：职能工具围栏总开关
    /// `agents.profession_tool_fence` 世代快照读（模式的世代化形态
    /// ——以 config.json 为准，dashboard/CLI 改键下轮生效）。
    /// 缺省 **true**（围栏开）——关闭 = B 端任务装配不写 `AgentConfig.tools`
    /// 白名单（供给/派发双闸的权威判据为空 = 不围），已围着的实例也照常
    /// 放行（闸只看非空白名单）。无 config_path / 无代 = 默认开。
    /// pub：cluster_agent（nemesisbot）任务装配消费，跨 crate。
    pub fn current_profession_tool_fence(&self) -> bool {
        let Some(v) = self.config_generation() else {
            return true;
        };
        v.get("agents")
            .and_then(|a| a.get("profession_tool_fence"))
            .and_then(|b| b.as_bool())
            .unwrap_or(true)
    }

    /// worker 职能工具供给裁剪开关 `board.worker.tool_trim.enabled`
    /// 世代快照读（同上——以 config.json 为准，改键下轮生效，无需重启）。
    /// 缺省 **false**（D5 拍板：做成开关，默认关 = 零行为变化；CATALOG
    /// 的 tool_trim 声明常在，开闸才生效）。pub：cluster_agent（nemesisbot）
    /// 任务装配消费，跨 crate。
    pub fn current_worker_tool_trim(&self) -> bool {
        let Some(v) = self.config_generation() else {
            return false;
        };
        v.get("board")
            .and_then(|b| b.get("worker"))
            .and_then(|w| w.get("tool_trim"))
            .and_then(|t| t.get("enabled"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
    }

    /// 超限图片自动降采样开关（世代快照读；默认**开**，
    /// 极性与 doom_loop_approval 相反——读不到/键缺失按开处理，保持降采样
    /// 能力可用；不阻塞轮次）。
    pub(crate) fn current_image_downscale(&self) -> bool {
        let Some(v) = self.config_generation() else {
            return true;
        };
        v.get("agents")
            .and_then(|a| a.get("image_downscale"))
            .and_then(|b| b.as_bool())
            .unwrap_or(true)
    }

    /// （2026-11-06 三方对比整改） `agents.tool_result_cap` 世代快照读
    /// （模式；config.json 唯一真相源，dashboard/CLI 改键下轮生效）。
    /// 键路径 / 缺省 8000 / 负数钳 0 的单一真相源在
    /// `nemesis_config::resolve_tool_result_cap`（typed 字段同源）——此处
    /// 整段复用，不自建散表。无 config_path / 无代 = 缺省。0 = 关：prune
    /// 闸不裁（spill 层不受影响——那是可恢复性机制，不是封顶闸）。
    pub(crate) fn current_tool_result_cap(&self) -> usize {
        nemesis_config::resolve_tool_result_cap(self.config_generation().as_deref())
    }

    /// （持续性预算，2026-11-23 拍板二次修订）：`agents.turn_end_continues`
    /// 世代快照读（L18 模式；config.json 唯一真相源，dashboard/CLI 改键
    /// 下轮生效）。键路径 / 缺省 2=旧常量行为 / 显式 0=不限 opt-in /
    /// 负数与类型怪落缺省的单一真相源在
    /// `nemesis_config::resolve_turn_end_continues`（typed 字段同源）——
    /// 此处整段复用，不自建散表。0 = 不限：turn-end hook Continue 判定
    /// 不受次数封顶（拦停循环的兜底上界是 max_tool_iterations 迭代闸——
    /// 2026-11-23 起该键缺省 0=不限，迭代闸仅在显式配置非 0 时存在）；
    /// 有限值 N = 拦 N 次后第 N+1 次停车 fail-open 放行。
    pub(crate) fn current_turn_end_continues(&self) -> u32 {
        nemesis_config::resolve_turn_end_continues(self.config_generation().as_deref())
    }

    /// （2026-11-19 安全图谱批） `security.chat_scan` 世代快照读
    /// → (入站, 出站) 模式对。键路径/缺省/非法值语义的单一真相源
    /// `nemesis_config::resolve_chat_scan`（typed 字段同源）。无
    /// config_path / 无代 = 缺省（log / redact）。唯一消费点在 bus 出站
    /// 脱敏块内，定义随消费点双闸（批 0 编译裁剪：#26 属合规增强包射程
    /// ——security-only 组合下消费点缺席，定义同步缺席避免 dead_code；
    /// 本文件四个 W1/W5/W6 世代快照 getter 同纪律）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    pub(crate) fn current_chat_scan(
        &self,
    ) -> (nemesis_config::ChatScanMode, nemesis_config::ChatScanMode) {
        nemesis_config::resolve_chat_scan(self.config_generation().as_deref())
    }

    /// （同批） `security.untrusted_wrap` 世代快照读（缺省开，
    /// 极性与 image_downscale 同：读不到按开，包裹能力保持可用）。
    pub(crate) fn current_untrusted_wrap(&self) -> bool {
        nemesis_config::resolve_untrusted_wrap(self.config_generation().as_deref())
    }

    /// （2026-12-05） `security.data_routing.enabled` 世代快照读
    /// （缺省关——路由闸开了才有约束，缺省零行为变化）。定义随消费点
    /// 双闸（同 current_chat_scan）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    pub(crate) fn current_data_routing(&self) -> bool {
        nemesis_config::resolve_data_routing(self.config_generation().as_deref())
    }

    /// （2026-12-05） `security.data_residency` 段世代快照读 →
    /// 驻留策略（enabled / allowed_regions / warn_only）。键路径/缺省/
    /// action 解析的单一真相源 `nemesis_config::resolve_data_residency`
    /// （typed 字段同源）。唯一消费点在 turn.rs 入站跨境闸，定义随消费点
    /// 双闸（同 current_data_routing）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    pub(crate) fn current_data_residency(&self) -> nemesis_config::DataResidencyPolicy {
        nemesis_config::resolve_data_residency(self.config_generation().as_deref())
    }

    /// （同批） `security.result_scan` 世代快照读（缺省 note）。
    /// 唯一消费点在 tool_dispatch 注入尾注，定义随消费点双闸（同
    /// current_chat_scan）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    pub(crate) fn current_result_scan(&self) -> nemesis_config::ResultScanMode {
        nemesis_config::resolve_result_scan(self.config_generation().as_deref())
    }

    /// 429 重试环：`agents.defaults.rate_limit_retries` 世代快照读
    /// （世代化——以 config.json 为准，改键下轮生效）。无 config_path /
    /// 无代 = 默认 10（default_rate_limit_retries 同源口径）。
    pub(crate) fn current_rate_limit_retries(&self) -> i64 {
        let Some(v) = self.config_generation() else {
            return 10;
        };
        v.get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get("rate_limit_retries"))
            .and_then(|n| n.as_i64())
            .unwrap_or(10)
    }

    /// `agents.defaults.<key>` 世代快照读（世代化，
    /// 同 [`Self::current_rate_limit_retries`] 口径）。解析失败或缺键 = 默认值。
    /// pub(crate)：loop/token_budget.rs 的 session_token_budget
    /// 世代读复用同一配置来源。
    pub(crate) fn agents_defaults_u64(&self, key: &str, default: u64) -> u64 {
        let Some(v) = self.config_generation() else {
            return default;
        };
        v.get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get(key))
            .and_then(|n| n.as_u64())
            .unwrap_or(default)
    }

    /// `agents.defaults.<key>` 世代快照读——Option 形态：`None` = 缺键
    /// （caller 据此区分「未配置走跟随」与「显式配置直接采信」）。
    pub(crate) fn agents_defaults_opt_u64(&self, key: &str) -> Option<u64> {
        self.config_generation()?
            .get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get(key))
            .and_then(|n| n.as_u64())
    }

    /// 单次上游调用包裹超时（秒）。0 = 关闭（旧行为）。
    ///
    /// 语义三层（超时阶梯纪律：外层必须大于内层——CLAUDE.md）：
    /// ① 显式配置 `agents.defaults.provider_call_timeout_secs`（含 0=关）
    ///    直接采信——用户预算意志优先（与 tier `model_tier != auto` 同哲学）；
    /// ② 缺省**跟随**活跃模型 provider 请求超时（per-model `timeout_secs`
    ///    别名 `timeout`，解析与 ProviderResolution 构造同源
    ///    `resolve_active_timeout_secs`）+ [`PROVIDER_CALL_TIMEOUT_MARGIN_SECS`]，
    ///    内层 HTTP 超时先放弃（分类准确），外层纯兜底；
    /// ③ 无代 / 条目缺席 / per-model 未设 → lane 默认 + 余量
    ///    （= [`default_provider_call_timeout_secs`]）。
    /// 旧默认恒 480：低于内层 600——480~600s 诚实慢响应被外层误杀、
    /// per-model 放宽被静默截断（BUG-20261108-030）。
    pub(crate) fn current_provider_call_timeout_secs(&self) -> u64 {
        self.current_provider_call_timeout_secs_override(None)
    }

    /// BUG-20261208-074：支持 detached 覆盖模型读取自身 per-model 超时阶梯。
    pub(crate) fn current_provider_call_timeout_secs_override(
        &self,
        override_model: Option<&str>,
    ) -> u64 {
        if let Some(v) = self.agents_defaults_opt_u64("provider_call_timeout_secs") {
            return v;
        }
        let provider_secs = match self.config_generation() {
            Some(v) => {
                let active = match override_model {
                    Some(m) => m.to_string(),
                    None => self.active_model.read().clone(),
                };
                nemesis_config::resolve_active_timeout_secs(&v, &active)
            }
            None => 0,
        };
        let effective = if provider_secs > 0 {
            provider_secs
        } else {
            crate::r#loop::rate_limit::PROVIDER_LANE_DEFAULT_TIMEOUT_SECS
        };
        effective.saturating_add(crate::r#loop::rate_limit::PROVIDER_CALL_TIMEOUT_MARGIN_SECS)
    }

    /// 限流重试环总预算（秒）。0 = 不限。
    pub(crate) fn current_rate_limit_budget_secs(&self) -> u64 {
        self.agents_defaults_u64("rate_limit_budget_secs", DEFAULT_RATE_LIMIT_BUDGET_SECS)
    }

    /// 网络等待环（B66）：`agents.defaults.network_wait_retries` 世代快照读
    /// （同 [`Self::current_rate_limit_retries`] 口径）。缺键 = 默认 10；
    /// 0 = 禁环（不可达形态落回 transient 快速环，即 2026-12-27 前行为）。
    pub(crate) fn current_network_wait_retries(&self) -> i64 {
        let Some(v) = self.config_generation() else {
            return crate::r#loop::rate_limit::DEFAULT_NETWORK_WAIT_RETRIES;
        };
        v.get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get("network_wait_retries"))
            .and_then(|n| n.as_i64())
            .unwrap_or(crate::r#loop::rate_limit::DEFAULT_NETWORK_WAIT_RETRIES)
    }

    /// 网络等待环总预算（秒）。0 = 不限。
    pub(crate) fn current_network_wait_budget_secs(&self) -> u64 {
        self.agents_defaults_u64(
            "network_wait_budget_secs",
            crate::r#loop::rate_limit::DEFAULT_NETWORK_WAIT_BUDGET_SECS,
        )
    }

    /// a: capability tier currently in effect (small-model-tool-robustness).
    pub fn tier(&self) -> nemesis_types::capability::ModelTier {
        *self.tier.read()
    }

    /// 当前活跃模型 id（解析后的模型名，非别名；审计/展示用—— 冲突硬解
    /// 决策流卡记「哪个模型做的硬解」）。切换走 [`Self::set_active_model`]
    /// （⚠️ 2026-11-25 起 `/model` slash 切换臂已停用，该函数仅为 pub API）。
    pub fn active_model(&self) -> String {
        self.active_model.read().clone()
    }

    /// a: override the capability tier (e.g. after resolving it from the
    /// active model config at construction, or after `model set-tier`).
    pub fn set_tier(&self, tier: nemesis_types::capability::ModelTier) {
        info!("[AgentLoop] Capability tier set: {}", tier);
        *self.tier.write() = tier;
    }

    /// 记录级 tier 钉死。`Some` = 档位以
    /// 记录为准（[`Self::refresh_active_tier`] 短路——换模型/config
    /// 重解析都不覆盖）；`None` = 回落 config 驱动（主/项目 loop 语义）。
    /// 设置时同步落当前 tier（下一轮供给闸立即可见，不等 refresh 触发点）。
    pub fn set_tier_override(&self, tier: Option<nemesis_types::capability::ModelTier>) {
        *self.tier_override.write() = tier;
        if let Some(t) = tier {
            info!("[AgentLoop] Capability tier pinned: {}", t);
            *self.tier.write() = t;
        }
    }

    /// per-loop 附加隐藏表（自建 agent tool_policy 折算；见字段文档）。
    /// 全量替换语义——调用方每次传完整清单。空表 = 清除。
    pub fn set_extra_hidden_tools(&self, tools: Vec<String>) {
        *self.extra_hidden_tools.write() = tools;
    }

    /// 循环流程策略槽（WASM 样板工程；`policy` 模块承载设计定义）。
    /// 全量替换语义，镜像 [`Self::set_extra_hidden_tools`]；传入哨兵
    /// （`Builtin*Policy`）即回退内置路径。
    pub fn set_compact_policy(
        &self,
        policy: std::sync::Arc<dyn crate::r#loop::policy::CompactPolicy>,
    ) {
        *self.compact_policy.write() = policy;
    }

    /// 终答裁决策略槽注入（见 [`Self::set_compact_policy`]）。
    pub fn set_final_judge_policy(
        &self,
        policy: std::sync::Arc<dyn crate::r#loop::policy::FinalJudgePolicy>,
    ) {
        *self.final_judge_policy.write() = policy;
    }

    /// 参数校验策略槽注入（见 [`Self::set_compact_policy`]）。
    pub fn set_validation_policy(
        &self,
        policy: std::sync::Arc<dyn crate::r#loop::policy::ValidationPolicy>,
    ) {
        *self.validation_policy.write() = policy;
    }

    /// 标题回调槽注入（单点回调形态；`None` = 内置小模型路径）。
    pub fn set_title_callback(
        &self,
        cb: Option<std::sync::Arc<dyn crate::r#loop::policy::TitleCallback>>,
    ) {
        *self.title_callback.write() = cb;
    }

    /// （connector 独占接管）：独占隐藏表供给器注入（装配点
    /// nemesisbot agent_factory，loop Arc 定型后调）。闭包每次现扫（连接器
    /// 注册表 + sidecar 例外 + MCP 工具快照）——磁盘真相，无失效通知问题；
    /// server 升级换工具集，下一次工具面构建即按当下真相重算。
    pub fn set_exclusive_hidden_provider(
        &self,
        f: std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    ) {
        *self.exclusive_hidden_provider.write() = Some(f);
    }

    /// 当前独占隐藏表（供给器现算）。供给器缺省 = 空表——治理补全
    /// 起主 loop 与统一工厂（项目 / selfbuilt 记录 loop）
    /// 共用 `register_connector_governance` 装配（独占接管全覆盖）；**集群
    /// worker 不注入**（v1 决策：worker 不开行动面）。与
    /// `current_hidden_tools`（绝对闸）分开消费：独占闸在 dispatch 端是
    /// 出处感知的（`connector-binding` 通道放行），两表混用会让的
    /// 隐藏也被绑定回灌绕过。
    ///
    /// 层级闸（计划明文「总开关关 = 独占闸一并释放，全部回原生直通」）：
    /// 总闸关闭时此表恒空——否则治理面（connector_find/invoke）已被供给闸
    /// 裁掉、原生工具又被独占表扣住，能力落入「两边都调不到」的砖死态。
    /// 短路收口在本方法，供给/分发两个消费点自动同源。
    pub(crate) fn current_exclusive_hidden_tools(&self) -> Vec<String> {
        if !self.current_connectors_enabled() {
            return Vec::new();
        }
        match self.exclusive_hidden_provider.read().as_ref() {
            Some(f) => f(),
            None => Vec::new(),
        }
    }

    /// （connector 总开关）：`connectors.enabled` 世代快照读。
    /// 缺省 **true**——`ConnectorsConfig` 的 serde default 与字段文档语义
    /// （「总闸（false = connector_find/connector_invoke 两工具不上供给面）」
    /// 的反面）对齐：无 config_path / 缺键 / 坏 JSON / 读失败一律按「开」，
    /// 默认态「装了即生效」不因读失败翻转。
    pub(crate) fn current_connectors_enabled(&self) -> bool {
        self.config_generation()
            .and_then(|v| {
                v.get("connectors")
                    .and_then(|c| c.get("enabled"))
                    .and_then(|e| e.as_bool())
            })
            .unwrap_or(true)
    }

    /// （二轮复评）：per-loop tool_policy allow 白名单（见字段
    /// 文档）。全量替换语义——调用方每次传完整清单。空表 = 清除（无白名单
    /// 语义，供给/dispatch 双闸直通）。
    pub fn set_tool_policy_allow(&self, tools: Vec<String>) {
        *self.tool_policy_allow.write() = tools;
    }

    /// 当前生效 allow 白名单快照（槽值现读）。pub 可观测面——工厂/
    /// 管理页消费（供给闸本身在 crate 内 `build_tool_defs`）。
    pub fn tool_policy_allow(&self) -> Vec<String> {
        self.tool_policy_allow.read().clone()
    }

    /// 当前生效隐藏表快照（extra ∪ config 单点合并）。pub 可观测面
    /// ——nemesisbot 侧工厂/管理页消费（供给闸本身在 crate 内
    /// `build_tool_defs`，此处只出快照）。
    pub fn effective_hidden_tools(&self) -> Vec<String> {
        self.current_hidden_tools()
    }

    /// 单工具是否被当前隐藏表命中（同一匹配器、同一现读——与 dispatch
    /// 端绝对闸同源）。pub 判定面——连接器镜像枚举（connector_tools）用它
    /// 把隐藏工具滤出镜像清单：是绝对闸（任何出处都拒），镜像列出
    /// 也调不动，枚举面必须同源过滤（否则 find 列出、invoke 拒绝的死链）。
    pub fn tool_matches_hidden_config(&self, name: &str) -> bool {
        super::tool_defs::tool_name_matches_hidden(&self.current_hidden_tools(), name)
    }

    /// （devtool-upgrade）：当前工作模式。
    pub fn mode(&self) -> crate::types::AgentMode {
        *self.mode.read()
    }

    /// mode Arc 句柄——`PlanPresentHandle` 与 loop 共享同一
    /// 份模式状态（工具批准侧直接翻转，loop 下轮供给闸读到的就是 build）。
    pub fn mode_arc(&self) -> Arc<parking_lot::RwLock<crate::types::AgentMode>> {
        self.mode.clone()
    }

    /// 翻转工作模式并广播 `ModeChanged`（session_key/chat_id 供 web
    /// pump 路由到会话徽标；传空串 = 只进 SSE）。重复设置同一模式仍是
    /// 幂等无害（徽标确认刷新），事件照发——调用方（/plan /build 臂）已经
    /// 在语义上表达「我要切到 X」而非「X 变了」。
    pub fn set_mode_with_event(
        &self,
        mode: crate::types::AgentMode,
        session_key: &str,
        chat_id: &str,
    ) {
        *self.mode.write() = mode;
        info!("[AgentLoop] Agent mode set: {}", mode.as_str());
        let event = nemesis_types::agent::AgentEvent::ModeChanged {
            session_key: session_key.to_string(),
            chat_id: chat_id.to_string(),
            mode: mode.as_str().to_string(),
        };
        if let Some(tx) = self.agent_event_tx.read().as_ref() {
            // 无订阅者（CLI / 无人在线）= 观察者通道空转，静默忽略。
            let _ = tx.send(event);
        }
    }

    /// Plan 模式只读供给白名单。命中者才进 tool_defs（MCP 前缀工具与
    /// spawn 除外——MCP 语义未知不猜，采取「plan 只 deny 已知写」
    /// 立场；spawn 保留供给，分发闸在子代理深度同样生效=纵深）。
    /// 曾前瞻列入的 question/multiedit均已落码，
    /// 本表沿用语义不变。：供给闸与分发闸契约对齐——本表
    /// 供给的工具不得被分发闸 100% 拒：剔除 cron（调度=延迟副作用，
    /// 静态表归 ProcessExec，分发闸必拒，不供给被拒工具）；todowrite
    /// 保留（计划草稿，分发闸在 declared_write 臂豁免，见 tool_dispatch）。
    pub(crate) const PLAN_MODE_TOOLS: &'static [&'static str] = &[
        "read_file",
        "list_dir",
        "grep",
        "git",
        "web_fetch",
        "lsp",
        "mcp_list",
        "memory_search",
        "memory_list",
        "skills_list",
        "skills_info",
        "find_skills",
        "cli_reference",
        "sleep",
        "message",
        "history_search",
        "todowrite",
        "question",
        "present_plan",
    ];

    /// 分发端写类集合（Plan 模式拦截对象）。**有意偏离计划字面**
    /// （MOVE_TOOLS 全量并集会把 read_file/grep/list_dir/git 四个只读工具
    /// 也拦掉——与计划自己的供给白名单矛盾）：取「可变更外部状态」语义集
    /// = MOVE_TOOLS 去掉四个只读 + multiedit（已落码）。
    /// exec/run_script 可落盘必拦；git 的写子命令由安全 8 层管线与自
    /// 管，模式层不重复。
    pub(crate) const PLAN_MODE_WRITE_TOOLS: &'static [&'static str] = &[
        "exec",
        "run_script",
        // cargo/npm/go 构建落 target//node_modules/——
        // 「可变更外部状态」同语义，plan 模式一并拦。
        "run_checks",
        "write_file",
        // 2026-11-06：append_file 并入 edit_file（action=append），plan 闸
        // 拦截面由 edit_file 条目一并承载。
        "edit_file",
        "delete_file",
        "create_dir",
        "delete_dir",
        "multiedit",
        // BUG-20261204-002：落盘效果面补齐——generate_image 写
        // workspace/images/、board_asset fetch 下载落盘，静态档归
        // NetworkRequest 不进 declared_write 写类，plan 模式 stale-cache
        // 调用可落盘写；两者 plan 模式不供给，整表拦无契约冲突。
        "generate_image",
        "board_asset",
    ];

    /// a: set the config.json path. After this, the tier is re-resolved
    /// live from config.json on every model switch and whenever the file
    /// content changes (dashboard model add, CLI `model set-tier`). config.json is the
    /// single source of truth — there is no stale per-model snapshot to keep in
    /// sync. Called by `agent_factory` at gateway startup.
    ///
    /// 绑定即**强制发布**世代（重绑同语义）——装配期预热世代缓存，首轮
    /// 读者即有代可持（既有测试在绑定后立即读 reader，依赖此处发布）。发布
    /// 失败（文件缺失/坏 JSON）诚实留痕、无代可发，读者回落各自缺省。
    pub fn set_config_path(&self, path: std::path::PathBuf) {
        *self.config_path.write() = Some(path);
        self.republish_config_generation(true);
    }

    /// 会话独立配置 overlay 绑定（项目会话独立配置分层装载批 3）：项目
    /// loop 装配点把 `<agent_home>/config/config.json` 绑进来后，世代层
    /// 每次发布读双文件（主档 + overlay）出合并视图（overlay 优先）。
    /// `Some(path)` 绑定 / `None` 解绑（运维面留口，当前装配链恒 Some）。
    /// **两序安全**：先本 setter 后 `set_config_path`、或先 path 后本
    /// setter——两序都会在最后一个绑定处 force 重发布，合并视图从当前
    /// 两个路径现算（force 跳过内容闸，绑定即发布，与 set_config_path
    /// 同语义）。
    ///
    /// 装配期绑定到尚未物化的 overlay 文件是合法预备态（惰性物化：首次
    /// 资产写入才建 home，overlay 更晚）——发布时缺席 = overlay_raw None，
    /// 与单文件行为同语义；文件出现后 round start / 模型切换 / 下次
    /// 绑定任一发布点自动捕获（内容闸字节比对，不赌钟）。
    pub fn set_config_overlay_path(&self, path: Option<std::path::PathBuf>) {
        *self.config_overlay_path.write() = path;
        self.republish_config_generation(true);
    }

    /// 当前绑定的 overlay 路径（`None` = 无 overlay 面）。pub——项目
    /// 热切链（`ProjectLoopManager::reload_providers`）per-loop 分层解析
    /// 用（模型 resolution 从主档+overlay 合并视图现算，与 loop 世代层
    /// 同源）。
    pub fn config_overlay_path(&self) -> Option<std::path::PathBuf> {
        self.config_overlay_path.read().clone()
    }

    /// prompt-pack pro：注入提示词体系。启动装配型（system
    /// prompt 与描述档位随实例冻结，运行时改 `agents.prompt_system` 需重启
    /// 生效）。Classic（缺省）= 工具描述恒回落注册表原文。
    pub fn set_prompt_system(&self, system: crate::prompt::PromptSystem) {
        *self.prompt_system.write() = system;
    }

    /// (devtool-upgrade): inject the shared layered pricing store
    /// (workspace/data). of the three-tier `context_window` resolution —
    /// when config.json has no explicit `context_window` for the active
    /// model, `PricingStore::lookup` (custom > downloaded > embedded, with
    /// bare-suffix matching) supplies `max_input_tokens`. `None` (not
    /// injected / open failed) skips straight to fallback.
    pub fn set_pricing_store(&self, store: std::sync::Arc<nemesis_data::PricingStore>) {
        *self.pricing_store.write() = Some(store);
    }

    /// （devtool-upgrade）：注入共享 LspManager 单例（与 LspTool
    /// 同一实例——SharedResources.lsp_manager）。编辑后诊断回灌
    /// （修复闭环）消费；`None`（未注入 / standalone）→ 反馈静默跳过。
    #[cfg(feature = "lsp")]
    pub fn set_lsp_manager(&self, mgr: Arc<nemesis_lsp::LspManager>) {
        *self.lsp_manager.write() = Some(mgr);
    }

    /// 诊断回灌触发写工具枚举表——
    /// dispatch 侧门（tool_batch 器官 8c）与核心闸
    /// （[`Self::apply_diagnostics_feedback`]）同源消费。计划 §冲突面登记
    /// 钦定放 config_watch.rs，规避 loop.rs 主体的同文件冲突（Wave 2 的
    /// ）。multiedit 的 args 形态是 `edits[].path`（非顶层 path），
    /// 路径提取见 [`extract_diag_feedback_paths`]。
    #[cfg_attr(not(feature = "lsp"), allow(dead_code))]
    pub(crate) const DIAGNOSTICS_WRITE_TOOLS: &'static [&'static str] =
        &["write_file", "edit_file", "multiedit"];

    /// 读 `agents.defaults.diagnostics_loop`（世代快照读，同
    /// `current_tool_doc_folding` 的世代化模式——dashboard/CLI 可在网
    /// 关运行中翻转开关，下轮生效）。缺段 / standalone → 全默认（能力
    /// 扩展起默认 `enabled=true`；standalone 无 manager 注入时反馈链路
    /// 自幂等跳过，不受默认翻转影响）。
    #[cfg(feature = "lsp")]
    pub(crate) fn current_diagnostics_loop(&self) -> nemesis_config::DiagnosticsLoopConfig {
        let Some(v) = self.config_generation() else {
            return Default::default();
        };
        v.get("agents")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get("diagnostics_loop"))
            .and_then(|s| {
                serde_json::from_value::<nemesis_config::DiagnosticsLoopConfig>(s.clone()).ok()
            })
            .unwrap_or_default()
    }

    /// 编辑后诊断回灌核心（修复闭环：「落盘 → 触发诊断 → 等 ERROR →
    /// please fix」）。调用点在工具结果
    /// 进 spill/gate 管线**之前**——反馈与工具结果同走一条模型可见管线。
    ///
    /// 全部失败/未命中路径**静默原样返回**（开关关 / 非触发写工具 / 无
    /// manager / 语言无服务器 / 同步失败 / 无 ERROR）——诊断永不拖垮工具
    /// 调用。ERROR 级取 ≤`max_errors` 条追加（`max_errors` 为**跨
    /// 文件聚合后的总量上限**）。
    ///
    /// 触发写工具扩到 4 个（枚举表
    /// [`Self::DIAGNOSTICS_WRITE_TOOLS`] 统一定义）；`paths` 支持多路径
    /// （multiedit = `edits[].path` 去重集）。
    ///
    ///
    /// - **跨文件聚合**——不只查本次编辑文件：`prev_touched`（会话级登记，
    ///   见 [`DiagnosticsTouchRegistry`]）里 mtime 仍与登记锚点一致的文档
    ///   一并被动读诊断（drain 等待窗口顺带收割全部已 open uri 的推送，
    ///   其余文档零额外等待）。聚合序 = 编辑文件在前（保调用序），其余
    ///   touched 文档按登记序垫后。
    /// - **stale 过滤（版本感知竞速）**——其他 touched 文档回灌前比对
    ///   当前 mtime 与登记锚点（采集时的 mtime）：不一致 = 诊断早于最后
    ///   一次写入（本会话经 exec 改的 / 外部改的）→ 丢弃，宁缺勿假。
    ///   编辑文件本身是本轮 touch 后现采的，天然新鲜。
    /// - 返回值第二元 = 本轮**成功采集**文档的 (path, 采集时 mtime) 锚点，
    ///   调用方（[`Self::diagnostics_feedback`]）回写会话登记——0 错误的
    ///   干净文档也登记（后续别的文件写入触发聚合时它才有据可查）。
    ///
    /// 文档同步用 [`nemesis_lsp::LspManager::touch_file`]（读盘下发）而非
    /// `notify_change`：edit_file 的最终内容无法从 args 重建，以磁盘
    /// 为准；write_file 读盘等价（execute 返回即写完）。同步策略：
    /// **先全量 touch、再单轮 drain**（等首个编辑文件）——`drain_pushes`
    /// 收割的是 session 全部 uri 的推送，逐文件串行等会让干净文件各吃满
    /// `wait_max_ms`（multiedit 多文件时等待税线性放大）。
    #[cfg(feature = "lsp")]
    pub(crate) async fn apply_diagnostics_feedback(
        mgr: Option<&nemesis_lsp::LspManager>,
        cfg: nemesis_config::DiagnosticsLoopConfig,
        tool_name: &str,
        paths: &[&str],
        prev_touched: &[(std::path::PathBuf, std::time::SystemTime)],
        result: &str,
    ) -> (String, Vec<(std::path::PathBuf, std::time::SystemTime)>) {
        let unchanged = (result.to_string(), Vec::new());
        if !cfg.enabled || !Self::DIAGNOSTICS_WRITE_TOOLS.contains(&tool_name) {
            return unchanged;
        }
        let Some(mgr) = mgr else {
            return unchanged;
        };
        // 编辑集：保序去重 + 注册语言 + 该语言有已安装服务器（探测是纯
        // PATH 查找，不 spawn 进程）。
        let mut edited: Vec<&str> = Vec::new();
        for &p in paths {
            if edited.contains(&p) {
                continue;
            }
            let Some(lang) = nemesis_lsp::registry::lang_for_path(std::path::Path::new(p)) else {
                continue;
            };
            if !nemesis_lsp::registry::server_available(lang) {
                continue;
            }
            edited.push(p);
        }
        if edited.is_empty() {
            return unchanged;
        }
        // 逐文件同步（读盘下发 didOpen/didChange）；失败者剔除（best-effort）。
        let mut synced: Vec<&str> = Vec::new();
        for &p in &edited {
            if mgr.touch_file(std::path::Path::new(p)).await.is_ok() {
                synced.push(p);
            }
        }
        if synced.is_empty() {
            return unchanged;
        }
        // 单轮 drain：等首个编辑文件的推送，窗口内顺带收割 session 全部
        // uri 的推送（跨文件聚合的数据来源）。
        let _ = mgr
            .wait_for_diagnostics(std::path::Path::new(synced[0]), 150, cfg.wait_max_ms)
            .await;
        // 编辑文件诊断（首者 drain 已收割，其余被动读缓存）+ 采集锚点。
        let mut collected: Vec<(String, Vec<nemesis_lsp::proto::Diagnostic>)> = Vec::new();
        let mut anchors: Vec<(std::path::PathBuf, std::time::SystemTime)> = Vec::new();
        for &p in &synced {
            let path = std::path::Path::new(p);
            let diags = mgr.diagnostics_for(path).await;
            collected.push((p.to_string(), diags));
            // 锚点 = 采集时 mtime（后续 stale 判定基准）；stat 失败不登记。
            if let Ok(m) = std::fs::metadata(path).and_then(|m| m.modified()) {
                anchors.push((path.to_path_buf(), m));
            }
        }
        // 其他已登记文档：stale 过滤后被动读（无额外等待）。编辑集已覆盖
        // 的跳过（本轮现采的新鲜结果优先，避免重复条目）。
        for (p, at) in prev_touched {
            if synced.iter().any(|s| std::path::Path::new(*s) == p) {
                continue;
            }
            if !diag_is_fresh(p, *at) {
                continue;
            }
            let diags = mgr.diagnostics_for(p).await;
            if !diags.is_empty() {
                collected.push((p.display().to_string(), diags));
            }
        }
        // 聚合 error-only + cap（跨文件总量，编辑文件优先占预算）。
        let mut used = 0usize;
        for (_, ds) in collected.iter_mut() {
            ds.retain(|d| d.severity == 1);
            let keep = cfg.max_errors.saturating_sub(used).min(ds.len());
            ds.truncate(keep);
            used += keep;
        }
        collected.retain(|(_, ds)| !ds.is_empty());
        if collected.is_empty() {
            return (result.to_string(), anchors);
        }
        // 格式化：单文件保持旧字节兼容形态；多文件每条带 path 前缀。
        let n: usize = collected.iter().map(|(_, ds)| ds.len()).sum();
        let mut out = String::with_capacity(result.len() + 96 * n);
        out.push_str(result);
        if collected.len() == 1 {
            let (path, ds) = &collected[0];
            out.push_str(&format!(
                "\n\n[LSP] {} error(s) detected in {}, please fix:",
                ds.len(),
                path
            ));
            for d in ds {
                out.push_str(&format!(
                    "\n- L{}:{} {} ({})",
                    d.range_start.0 + 1,
                    d.range_start.1 + 1,
                    d.message,
                    d.source.as_deref().unwrap_or("lsp")
                ));
            }
        } else {
            out.push_str(&format!(
                "\n\n[LSP] {} error(s) detected in {} files, please fix:",
                n,
                collected.len()
            ));
            for (path, ds) in &collected {
                for d in ds {
                    out.push_str(&format!(
                        "\n- {}:L{}:{} {} ({})",
                        path,
                        d.range_start.0 + 1,
                        d.range_start.1 + 1,
                        d.message,
                        d.source.as_deref().unwrap_or("lsp")
                    ));
                }
            }
        }
        (out, anchors)
    }

    /// dispatch 现场包装——读共享 manager + 新鲜 config + 会话级
    /// touched 登记后委托核心。锁纪律：parking_lot guard 绝不跨
    /// await——登记快照先短锁取出，采集完成后短锁回写锚点。
    #[cfg(feature = "lsp")]
    pub(crate) async fn diagnostics_feedback(
        &self,
        session_key: &str,
        tool_name: &str,
        paths: &[String],
        result: &str,
    ) -> String {
        if !Self::DIAGNOSTICS_WRITE_TOOLS.contains(&tool_name) {
            return result.to_string();
        }
        let cfg = self.current_diagnostics_loop();
        if !cfg.enabled {
            return result.to_string();
        }
        let mgr = self.lsp_manager.read().clone();
        let Some(mgr) = mgr.as_deref() else {
            return result.to_string();
        };
        let refs: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
        let prev = self
            .diagnostics_touched
            .lock()
            .snapshot_session(session_key);
        let (out, anchors) =
            Self::apply_diagnostics_feedback(Some(mgr), cfg, tool_name, &refs, &prev, result).await;
        if !anchors.is_empty() {
            self.diagnostics_touched
                .lock()
                .record_anchors(session_key, &anchors);
        }
        out
    }

    /// 内置 slash 命令名（与 [`Self::handle_command_with_context`] 的 match 臂
    /// **同步维护**）：自定义命令表命中这些名字时跳过改写——内置优先。
    /// `compact`/`clear`/`undo` 是会话维护命令（gate 内 `parse_maintenance_command`
    /// 拦截，有副作用，同样不许被自定义命令表遮蔽）；`plan`/`build` 是
    /// 模式切换（gate 内独立臂，要先拿 chat_id 发布 ModeChanged）；
    /// `approve`/`deny` 是 IM 审批卡回执（gate `parse_approval_reply` 短路，
    /// 遮蔽 = 丢静态确认 + 误起 agent 轮）；`discipline` 是纪律切换
    /// （gate 独立臂）。清单本体收敛到
    /// `nemesis_types::constants::BUILTIN_SLASH_COMMANDS`
    /// （dashboard `commands.list` 的 `builtins` 下发同源），这里只做转发。
    /// BUG-20261118-093：**新增 gate 短路臂必须同步补清单**。
    pub(crate) const BUILTIN_SLASH_COMMANDS: &'static [&'static str] =
        nemesis_types::constants::BUILTIN_SLASH_COMMANDS;

    /// a: re-resolve the capability tier against the currently active
    /// model by reading config.json live. Per-model `model_tier` is honoured:
    /// 显式 mini/normal/big 采信；`auto`/缺席 = Big（2026-11-28 检测退役）。
    /// A missing/unreadable config also falls back to Big. Called after every
    /// model switch and on config change.
    // 热重载收编登记：此处非纯数据加载（读 config 后写多个
    // AgentLoop 状态），HotReloader<T> 的 fn(&Path)->T 形状装不下——保留独立
    // 实现并登记（计划原文"诚实优于强行统一"）。收编需 trait 形状的 reloader。
    pub(crate) fn refresh_active_tier(&self) {
        // 记录级钉死在场 = 以记录为准，config 重解析不覆盖。
        if self.tier_override.read().is_some() {
            return;
        }
        let active = self.active_model.read().clone();
        // standalone（无 config_path）→ 保持启动 tier（旧语义；Big 回退只
        // 属于「绑定了 config 但代缺席」的失败路径）。
        if self.config_path.read().is_none() {
            return;
        }
        // 切换点先对账发布（盘上 config 可能已变——dashboard/CLI 改键），
        // 内容闸未变 = 现行代仍是盘上真相；再从现行代解析。无代（绑定后
        // 发布失败）→ 与「条目缺席」同口径落 Big，不再走名字启发式
        // （2026-11-28 检测退役）。
        self.republish_config_generation(false);
        let tier = self
            .config_generation()
            .map(|v| nemesis_types::capability::resolve_active_tier(&v, &active))
            .unwrap_or(nemesis_types::capability::ModelTier::Big);
        if *self.tier.read() != tier {
            info!(
                "[AgentLoop] Active model '{}' → capability tier {} (re-resolved from config.json)",
                active, tier
            );
            *self.tier.write() = tier;
        }
    }

    /// Resolve the active model's display id (`provider/name`, e.g.
    /// `deepseek/deepseek-v4-flash`) for the per-message "供应商·模型名"
    /// badge. Reads from the current config generation (; called once per
    /// assistant turn, negligible cost) — the generation is republished on
    /// model switch, so it can never go stale when the model switches. Falls
    /// back to the bare `active_model` when no generation is available
    /// (standalone mode) or the entry isn't found.
    pub(crate) fn current_display_model(&self) -> String {
        self.current_display_model_override(None)
    }

    /// BUG-20261208-074：支持 detached 覆盖模型解析自身展示名。
    pub(crate) fn current_display_model_override(&self, override_model: Option<&str>) -> String {
        let active = match override_model {
            Some(m) => m.to_string(),
            None => self.active_model.read().clone(),
        };
        let Some(v) = self.config_generation() else {
            return active;
        };
        nemesis_types::capability::resolve_display_model(&v, &active)
    }

    /// (half): the active model's reasoning-effort tier from
    /// config.json (`model set-effort`). None when unset/"off"/standalone.
    /// 带 detached 覆盖参数（BUG `board.plan.model`
    /// dead-key 修复）：`override_model` = Some 时按覆盖模型名查 per-model
    /// 键（planner 覆盖跑该模型的 effort 口径），None = 主
    /// active_model 原路径字节不变。
    pub(crate) fn current_reasoning_effort_override(
        &self,
        override_model: Option<&str>,
    ) -> Option<String> {
        let active = match override_model {
            Some(m) => m.to_string(),
            None => self.active_model.read().clone(),
        };
        let v = self.config_generation()?;
        nemesis_types::capability::resolve_reasoning_effort(&v, &active)
    }

    /// 会话级强度 override（2026-11-09）：`chat.set_effort` 写入。
    /// `Some(v)` = 设置（合法值集 off/low/medium/high，调用方校验）；
    /// `None` = 清除回落 config 模型级值。仅内存态——重启清空。
    ///
    /// 有界纪律（BUG-20261113-170，与 compact_state/summarizing 同约定）：
    /// 写入是显式 per-session 用户动作，此前完全无驱逐——每个设过的会话
    /// 留一条直到重启。超限时整体 clear（override 被清 = 会话回落 config
    /// 模型级值，无不变量破坏，用户可重设）。
    pub fn set_session_effort(&self, session_key: &str, effort: Option<String>) {
        let mut m = self.effort_overrides.write();
        match effort {
            Some(v) => {
                if m.len() > super::compact::SESSION_STATE_MAX_ENTRIES
                    && !m.contains_key(session_key)
                {
                    m.clear();
                }
                m.insert(session_key.to_string(), v);
            }
            None => {
                m.remove(session_key);
            }
        }
    }

    /// 会话级强度 override 读（`chat.get_effort` / 前端下拉初始化）。
    /// None = 该会话未设置，生效值为 config 模型级解析。
    pub fn session_effort(&self, session_key: &str) -> Option<String> {
        self.effort_overrides.read().get(session_key).cloned()
    }

    /// Resolve the active model's per-model output token cap (`max_output_tokens`)
    /// from config.json, used as the chat request's `max_tokens`. Reads config
    /// fresh each call (like `current_display_model`). Fallback chain:
    /// per-model `max_output_tokens` → env `NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS`
    /// → `agents.defaults.max_tokens` → caller-side `unwrap_or(DEFAULT_MAX_TOKENS)`
    /// (64K, see `nemesis_types::capability::DEFAULT_MAX_TOKENS`). Lets each
    /// model declare its real output ceiling so large files write in one shot
    /// instead of truncating at a blanket cap.
    /// 带 detached 覆盖参数（BUG `board.plan.model`
    /// dead-key 修复）：`override_model` = Some 时按覆盖模型名查 per-model
    /// 键（planner 覆盖跑该模型的 max_tokens 口径），None = 主
    /// active_model 原路径字节不变。
    pub(crate) fn current_max_tokens_override(&self, override_model: Option<&str>) -> Option<u32> {
        let active = match override_model {
            Some(m) => m.to_string(),
            None => self.active_model.read().clone(),
        };
        // BUG-20261206-085：env overlay 只进 typed，世代快照读 raw——env 显式
        // 设置作回退链中间级（per-model 仍最高；值域与文件键同闸 ≤0 = 缺席）。
        let env_default = nemesis_config::env_agents_max_tokens().filter(|n| *n > 0);
        let Some(cfg) = self.config_generation() else {
            return env_default.and_then(|n| u32::try_from(n).ok());
        };
        // 回退链：条目 max_output_tokens > env > agents.defaults.
        // max_tokens > 调用方 unwrap_or(DEFAULT_MAX_TOKENS)。旧实现跳过中间
        // 级——config 里 agents.defaults.max_tokens 在主轮路径是死键。
        nemesis_types::capability::resolve_max_output_tokens(&cfg, &active)
            .or(env_default)
            .or_else(|| nemesis_types::capability::resolve_agents_default_max_tokens(&cfg))
            // u32 值域外（负数 / >u32::MAX）= 配置坏值，按缺席处理（调用方
            // 回落 DEFAULT_MAX_TOKENS 默认）。裸 `as` 会把 -1 回绕成
            // 4294967291——请求带巨值 max_tokens 打爆 provider 400。
            .and_then(|n| u32::try_from(n).ok())
    }

    /// 本回合生效模型名：detached 覆盖优先，否则 loop 主 active_model。
    /// 单一裁决点——run_llm_loop 的 LlmRequest 事件 / active_model 形参 /
    /// boundary marker 都经它取值（覆盖回合的观测与实调一致）。
    pub(crate) fn effective_model(&self, instance: &AgentInstance) -> String {
        instance
            .detached_model_name()
            .unwrap_or_else(|| self.active_model.read().clone())
    }

    /// `agents.defaults.temperature` 的每轮世代快照读
    /// （BUG-20261204-023 死键接活——此前主循环硬编码 0.7，三条写路径
    /// env/config.set_field/OpenClaw 迁移 + SettingsView 编辑字段全部
    /// 落空）。键路径/缺省 0.7/值域 0..=2 校验的单一真相源在
    /// `nemesis_config::resolve_temperature`——此处整段复用，不自建散表。
    /// 无 config_path / 无代 = 缺省。f32 出参对齐 ChatOptions.temperature。
    pub(crate) fn current_temperature(&self) -> f32 {
        nemesis_config::resolve_temperature(self.config_generation().as_deref()) as f32
    }

    /// （机制加固）：`agents.defaults.max_tool_iterations`
    /// 的每轮世代快照读（世代化，同 [`Self::current_max_tokens`] 模式）
    /// ——dashboard / CLI 改值不再需要重启或等 mtime 翻转（organ 1 每轮消费）。
    /// None = 无代（standalone / 绑定后未发布）或键缺席——调用方回落启动值
    /// `config.max_turns`。负值照透传（消费侧 <=0 = 不限）。
    pub(crate) fn current_max_tool_iterations(&self) -> Option<i64> {
        // BUG-20261206-085：env overlay 只进 typed，世代快照读 raw——env
        // 显式设置优先（u32::MAX 闸与文件键同闸，越域值不得截断成「不限」）。
        if let Some(n) =
            nemesis_config::env_agents_max_tool_iterations().filter(|n| *n <= u32::MAX as i64)
        {
            return Some(n);
        }
        let v = self.config_generation()?;
        nemesis_types::capability::resolve_max_tool_iterations(&v)
    }

    /// （无人值守）：`agents.defaults.max_output_ceiling`
    /// 翻倍阶梯封顶的每轮世代快照读（世代化，同
    /// [`Self::current_max_tool_iterations`] 模式）。无代（standalone）或键
    /// 缺席/非法 → 默认 262144（resolver 权威定义
    /// [`nemesis_types::capability::resolve_max_output_ceiling`]）。
    pub(crate) fn current_max_output_ceiling(&self) -> u64 {
        self.config_generation()
            .map(|v| nemesis_types::capability::resolve_max_output_ceiling(&v))
            .unwrap_or(nemesis_types::capability::MAX_OUTPUT_CEILING_DEFAULT)
    }

    /// `agents.stream_concat_retry` 开关的
    /// 每轮世代快照读（世代化，同 [`Self::current_max_output_ceiling`]
    /// 模式）——流中断 transient 重试是否拼接续写（partial 作 assistant
    /// 前缀 + 续写提示）。**默认开**（拼接省 token）；显式 `false` =
    /// 回退「重试从头」。键缺席 / 类型错 / 无代（standalone 测试态）→ 默认开。
    pub(crate) fn current_stream_concat_retry(&self) -> bool {
        stream_concat_retry_from_value(self.config_generation().as_deref())
    }

    /// `agents.defaults.pre_pause_probe` 的
    /// 每次世代快照读（世代化，同 [`Self::current_max_output_ceiling`]
    /// 模式——以 config.json 为准）。standalone（无 config_path）/ 无代
    /// → 解析器默认值（开 + 240s）。在预算暂停路径消费（`loop/pre_pause_probe`）。
    pub(crate) fn current_pre_pause_probe(
        &self,
    ) -> nemesis_types::capability::PrePauseProbeSettings {
        let dflt = nemesis_types::capability::PrePauseProbeSettings {
            enabled: true,
            timeout_secs: nemesis_types::capability::PRE_PAUSE_PROBE_DEFAULT_TIMEOUT_SECS,
        };
        self.config_generation()
            .map(|v| nemesis_types::capability::resolve_pre_pause_probe(&v))
            .unwrap_or(dflt)
    }

    /// (sixth batch) + (devtool-upgrade)：active 模型的
    /// context_window（input token capacity）**三级解析链**：
    /// config.json 显式 `context_window`（用户最大）→ 价目表
    /// `max_input_tokens`（`PricingStore::lookup`，含 bare-suffix 匹配）→
    /// [`FALLBACK_CONTEXT_WINDOW`]（128k，由调用方
    /// `instance.context_window()` 兜底）。读 config 每次新鲜（同
    /// `current_max_tokens` 模式）。This closes the - leftover: the
    /// compaction thresholds in `maybe_summarize` were computed against a
    /// hardcoded 32000 regardless of the model's real window (a
    /// 200K-window model compacted 6× too early) — and replaces that
    /// fallback itself (32k → 128k + catalog lookup).
    pub(crate) fn current_context_window(&self) -> Option<usize> {
        self.current_context_window_with_source().0
    }

    /// [`Self::current_context_window`] 带来源标记（可观测）：
    /// `Some((窗口, "config" | "catalog"))`；未命中 → `(None, "fallback-128k")`
    /// ——调用方用 `instance.context_window()`（= [`FALLBACK_CONTEXT_WINDOW`]）。
    pub(crate) fn current_context_window_with_source(&self) -> (Option<usize>, &'static str) {
        let active = self.active_model.read().clone();
        let cfg = self.config_generation();
        let pricing = self.pricing_store.read().clone();
        resolve_context_window_tiered(cfg.as_deref(), &active, pricing.as_deref())
    }

    /// 压缩点一等公民化：有效压缩点世代快照读（世代化，同
    /// [`Self::current_context_window_with_source`] 模式——以 config.json
    /// 为准，`model set-compact-context` / Dashboard 改键下一轮压缩检查
    /// 即生效）。组合与钳制的统一定义在 [`resolve_compact_trigger`]；
    /// `fallback_window` = 三级链全 miss 时的兜底窗口——调用方传
    /// `instance.context_window()`（启动物化值 / 测试显式设置，旧路径语义
    /// 逐位保持）；来源标签相应记 `"instance"`。
    pub(crate) fn current_compact_trigger(&self, fallback_window: usize) -> super::CompactTrigger {
        let active = self.active_model.read().clone();
        let cfg = self.config_generation();
        let pricing = self.pricing_store.read().clone();
        resolve_compact_trigger(
            cfg.as_deref(),
            &active,
            pricing.as_deref(),
            (fallback_window, "instance"),
        )
    }

    /// （多模态 goal）：active 模型的 vision 能力（世代快照读，同
    /// [`current_max_tokens`] 世代化模式——以 config.json 为准，模型
    /// 中途切换 / 盘上改动经发布点自然生效）。standalone / 条目缺失 → 默认放行。
    pub(crate) fn current_vision(&self) -> nemesis_types::capability::VisionResolution {
        self.current_vision_override(None)
    }

    /// BUG-20261208-074：支持 detached 覆盖模型解析自身 vision 能力。
    pub(crate) fn current_vision_override(
        &self,
        override_model: Option<&str>,
    ) -> nemesis_types::capability::VisionResolution {
        let active = match override_model {
            Some(m) => m.to_string(),
            None => self.active_model.read().clone(),
        };
        let cfg = self.config_generation();
        let model = cfg
            .as_ref()
            .map(|v| nemesis_types::capability::resolve_active_vision(v, &active))
            .unwrap_or_else(nemesis_types::capability::vision_default_allow);
        // （vision 闸 lane 感知）：模型级解析折入通道维度——CLI 型 lane
        // 的 wire 载不了图，模型说支持也发不出去（此前 provider 4xx 才
        // 暴露）。effective = 模型 ∧ 通道。
        fold_lane_into_vision(model, lane_carries_images(cfg.as_deref(), &active))
    }

    /// per-model summarizer prefix-reuse switch (summarizer_prefix_reuse,
    /// default true — the main model keeps the prefix-reuse summary shape).
    /// `false` → the summary request falls back to the pre shape (single bare
    /// user message with `role: content` text concatenation), for cheap
    /// summarizer models that break the assumed warm KV prefix. Reads from the
    /// current config generation; no generation (standalone, no
    /// config_path) → default true.
    pub(crate) fn current_summarizer_prefix_reuse(&self) -> bool {
        let active = self.active_model.read().clone();
        self.config_generation()
            .and_then(|v| nemesis_types::capability::resolve_summarizer_prefix_reuse(&v, &active))
            .unwrap_or(true)
    }

    /// codemode（默认开 + 热生效联动）：注入装配期构造的
    /// code_run 工具实例。agent_factory 在 `Arc<AgentLoop>` 定型后调用
    /// （`set_loop` 需要弱引用，只能在装配期做）；此后开关切换全部走
    /// [`Self::check_config_reload`] 的注册状态比对，本方法只在装配期调用。
    #[cfg(all(feature = "codemode", not(target_os = "android")))]
    pub fn install_code_run_tool(&self, tool: std::sync::Arc<crate::code_run::CodeRunTool>) {
        *self.code_run_tool.write() = Some(tool);
    }

    /// codemode 热生效联动：比对 config 新鲜值与 code_run 注册状态，增删
    /// 注册表成员资格（复用装配期注入的同一实例）。**绝不盲目注册**——
    /// `register_plugin_tool` 撞名会改名 `_2`，必须先查在册。声明
    /// （declare_tool_operation）装配期已做且 dormant 无害，此处不撤销。
    #[cfg(all(feature = "codemode", not(target_os = "android")))]
    fn sync_codemode_registration(&self, cfg: &nemesis_config::CodeModeConfig) {
        let stored = self.code_run_tool.read().clone();
        let Some(tool) = stored else {
            return; // 装配期未注入（headless/项目 loop/集群 agent）——诚实缺席
        };
        let registered = self
            .tool_names()
            .iter()
            .any(|n| n == crate::code_run::CODE_RUN_TOOL_NAME);
        if cfg.enabled && !registered {
            self.register_plugin_tool(crate::code_run::CODE_RUN_TOOL_NAME.to_string(), tool);
            info!("[AgentLoop] codemode enabled via config reload; code_run registered");
        } else if !cfg.enabled && registered {
            self.remove_plugin_tool(crate::code_run::CODE_RUN_TOOL_NAME);
            info!("[AgentLoop] codemode disabled via config reload; code_run removed");
        }
    }

    /// a: detect config.json on-disk content changes and re-resolve
    /// the active model's tier if it changed. Runs once per LLM round, next to
    /// `check_mcp_reload`. Picks up dashboard model additions and CLI
    /// `model set-tier` while the gateway is running.
    ///
    /// 内容闸内建于 [`Self::republish_config_generation`]（基准 = 现行
    /// 代锚定的盘上原始字节，内容比对不赌钟—— Windows 粗时钟
    /// 下 mtime 等值判定同 tick 写入不可分辨）；闸未过 = 现行代仍是盘上
    /// 真相，整段跳过。**本方法即
    /// 「执行开始钉代」的执行点**——round start 发布新代后，round 内全部
    /// 读者持同一 Arc（读者绝不发布），嵌套不跨代。
    pub(crate) fn check_config_reload(&self) {
        if !self.republish_config_generation(false) {
            return;
        }
        debug!(
            generation = self.config_generation_seq(),
            "[AgentLoop] config.json changed; new generation published; re-resolving capability tier"
        );
        self.refresh_active_tier();
        // 用户显式改 config = 重置翻倍阶梯学习（下次撞顶重新起步，
        // 不让陈旧学习覆盖用户刚改的 max_output_tokens）。
        self.clear_escalated_floors();
        // C2 热生效（2026-11-20）：小模型杂务槽热换（codemode sync 同款
        // ——新代发布时比对键现值，变化才动槽；未注入 resolver = 零成本）。
        self.sync_small_model_slot();
        // codemode 热生效：新代发布时顺带比对开关与注册
        // 状态（起从现行代消费，不再二次直读盘）。`agents.codemode` 缺
        // 键落 serde 默认（enabled=true）——与 Config 结构体的缺键语义同源。
        #[cfg(all(feature = "codemode", not(target_os = "android")))]
        if let Some(v) = self.config_generation() {
            let cm = v
                .pointer("/agents/codemode")
                .and_then(|x| {
                    serde_json::from_value::<nemesis_config::CodeModeConfig>(x.clone()).ok()
                })
                .unwrap_or_default();
            self.sync_codemode_registration(&cm);
        }
    }

    /// effort 探针保鲜层③（2026-11-09）：真实使用中端点对强度值打 400
    /// （词表拒绝/方言失配/上游改了校验规则）→ 把该模型条目的
    /// `effort_probe` 标 `stale: true`。读侧面（`effort_marks_for_entry`）
    /// 见到 stale 即全档回落 ?（诚实未知），等重探（保存面/启动 sweep/
    /// 手动 `model probe`）写盘刷新。
    ///
    /// best-effort：写失败（config 路径未知/盘 IO/并发写竞态）只 debug
    /// ——失效标记绝不影响 agent turn 的终局语义。标记只加不清（重探
    /// 是整记录覆盖写，stale 自然消失）。
    pub(crate) fn mark_effort_probe_stale(&self, model_name: &str) {
        let Some(path) = self.config_path.read().clone() else {
            return;
        };
        mark_effort_probe_stale_at(&path, model_name);
    }

    /// A · 400 文案附探测建议（2026-11-09）的读侧：取该模型条目
    /// `effort_probe.accepted`（原始 wire 值）。None = 无探针记录（无
    /// 建议可附）；`Some(vec![])` = control=ignore 宽容端点（accepted
    /// 已作废清空，建议文案据此改口「档位实际不生效」）。best-effort
    /// 读盘：任何失败返回 None，绝不影响终局语义。
    pub(crate) fn effort_probe_accepted(&self, model_name: &str) -> Option<Vec<String>> {
        let path = self.config_path.read().clone()?;
        effort_probe_accepted_at(&path, model_name)
    }
}

/// [`AgentLoop::mark_effort_probe_stale`] 的自由函数核（单一真相源，
/// 方法只供 config 路径；自由形态供单测直测——不必造 AgentLoop）。
/// 读 → 找条目（find_model_entry 六层，BUG-20261225-003：身份=wire model
/// id 或别名皆命中）→ `effort_probe.stale=true`（幂等：已标过不重写）→
/// 原子语义化写回。任何 IO/解析失败静默 return（best-effort 标记绝不
/// 影响 agent turn）。
pub(crate) fn mark_effort_probe_stale_at(path: &std::path::Path, model_name: &str) {
    // 与 config.json 其他写者（save_config / update_raw_config / CLI
    // write_config_atomic）共用同一把写串行锁：无锁 RMW 的读旧快照回写
    // 会与并发写者（dashboard 保存 / 探针重写）交错丢更新。
    let _serial = nemesis_config::config_write_lock();
    // read_config_string 剥 BOM（裸读时记事本 BOM → parse 失败 → stale 标记
    // 静默不落盘，BUG-20261103-334 同族）。
    let Ok(raw) = nemesis_utils::fsutil::read_config_string(path) else {
        debug!(
            "[AgentLoop] effort stale mark: config unreadable at {}",
            path.display()
        );
        return;
    };
    let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    // BUG-20261225-003：目标条目定位复用 find_model_entry 六层单一真相源
    // （生产身份 = wire model id；单层 model_name 匹配漏无别名/别名≠wire id
    // 条目——BUG-20261221-043 同族）。裸指针恒等定位解析出的条目（Copy 值
    // 收尾借用），再取可变位改写。
    let target_ptr = match nemesis_types::capability::find_model_entry(&cfg, model_name) {
        Some(t) => t as *const serde_json::Value,
        None => return,
    };
    let Some(list) = cfg.get_mut("model_list").and_then(|v| v.as_array_mut()) else {
        return;
    };
    let mut marked = false;
    let idx = list
        .iter_mut()
        .position(|e| std::ptr::eq(e as *const serde_json::Value, target_ptr));
    if let Some(idx) = idx
        && let Some(probe) = list[idx]
            .get_mut("effort_probe")
            .and_then(|v| v.as_object_mut())
    {
        if probe.get("stale").and_then(|v| v.as_bool()) == Some(true) {
            return; // 已标记过，不重复写盘
        }
        probe.insert("stale".into(), serde_json::Value::Bool(true));
        marked = true;
    }
    if !marked {
        return; // 条目无 effort_probe = 无可失效判定
    }
    if let Ok(pretty) = serde_json::to_string_pretty(&cfg)
        && nemesis_utils::write_file_atomic(&path.to_string_lossy(), pretty.as_bytes(), 0o600)
            .is_err()
    {
        debug!(
            "[AgentLoop] effort stale mark: config write failed at {}",
            path.display()
        );
    }
}

/// [`AgentLoop::effort_probe_accepted`] 的自由函数核（单一真相源，方法
/// 只供 config 路径；自由形态供单测直测——不必造 AgentLoop）。读 → 找
/// 条目（find_model_entry 六层，BUG-20261225-003：身份=wire model id 或
/// 别名皆命中）→ 取 `effort_probe.accepted` 数组。任何 IO/解析失败返回
/// None（best-effort 建议绝不影响 agent turn）。
pub(crate) fn effort_probe_accepted_at(
    path: &std::path::Path,
    model_name: &str,
) -> Option<Vec<String>> {
    let raw = nemesis_utils::fsutil::read_config_string(path).ok()?;
    let cfg = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    let entry = nemesis_types::capability::find_model_entry(&cfg, model_name)?;
    let accepted = entry
        .get("effort_probe")?
        .get("accepted")?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    Some(accepted)
}

/// 开关解析纯函数（统一定义，[`AgentLoop::current_stream_concat_retry`]
/// 消费）：config 根值里读 `agents.stream_concat_retry`。**默认开**（
/// 拼接省 token）；显式 `false` = 回退「重试从头」。键缺席 / 类型错 /
/// config 不可用（None）→ 默认开。`true` 显式与缺省同语义（不区分）。
pub(crate) fn stream_concat_retry_from_value(config: Option<&serde_json::Value>) -> bool {
    config
        .and_then(|v| v.pointer("/agents/stream_concat_retry"))
        .and_then(|x| x.as_bool())
        != Some(false)
}

// ===========================================================================
// （vision 闸 lane 感知）通道载图能力——模型级 vision 解析的通道折入
// ===========================================================================

/// 通道载图解析纯函数：active 模型条目的接入形态能否随请求承载图片
/// 字节。协议推导与 provider 构造**同源**，且复刻生产两段式推导链：
/// config 层把条目 `model` 归一成 provider 限定 ref（含 `/` → 前缀小写
/// 直通；裸名 → `infer_provider_from_model` 补前缀，gateway ctx.rs 等
/// 17 处生产构造点 `llm_ref = provider_name/model_name` 同款），factory
/// 层 `resolve_provider_selection` 吃该 ref 裁决 ProviderType——CLI 前缀
/// 早退 / 显式协议 / 前缀推断的优先级由该函数单点裁决，这里不复制判定
/// 逻辑，杜绝「lane 判断与 factory 实际选路漂移」。
///
/// fail-open 放行（返回 true）：config 缺席 / 条目缺失 / model 字段为空 /
/// 协议解析失败时保持现状（模型级解析独裁）——通道维度只在有把握时才
/// 收窄能力，解析不出来不额外拦。HTTP 型 lane 恒 true（wire 本来就载图），
/// 所以放行向量与旧行为逐字节兼容。
pub(crate) fn lane_carries_images(cfg: Option<&serde_json::Value>, active_alias: &str) -> bool {
    let Some(v) = cfg else {
        return true;
    };
    let Some(entry) = nemesis_types::capability::find_model_entry(v, active_alias) else {
        return true;
    };
    let model_field = entry
        .get("model")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if model_field.is_empty() {
        return true;
    }
    // config 层同款归一（provider_resolver::resolve_from_model_config 的
    // 拆分规则）：前缀段小写 + 裸名补推断前缀。
    let llm_ref = if model_field.contains('/') {
        let (prefix, rest) = model_field.split_once('/').unwrap_or(("", &model_field));
        format!("{}/{}", prefix.to_lowercase(), rest)
    } else {
        format!(
            "{}/{}",
            nemesis_config::provider_resolver::infer_provider_from_model(&model_field),
            model_field
        )
    };
    let protocol = entry
        .get("protocol")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let fc = nemesis_providers::factory::FactoryConfig {
        llm_ref,
        protocol,
        ..Default::default()
    };
    match nemesis_providers::factory::resolve_provider_selection(&fc) {
        Ok(sel) => sel.provider_type.carries_images(),
        // 解析失败 = 通道维度无判据 → 放行（模型级 4xx 兜底不变）。
        Err(_) => true,
    }
}

/// 折入纯函数：effective = 模型 ∧ 通道。
/// - 模型级判否（supported=false）→ 原样保留（来源归因不换手：判否
///   原因是模型自身配置/探测，文案该说模型）；
/// - 模型级放行 + 通道判否 → `supported=false, source=Lane`；
/// - 其余（双方放行）→ 原样。
pub(crate) fn fold_lane_into_vision(
    model: nemesis_types::capability::VisionResolution,
    lane_carries: bool,
) -> nemesis_types::capability::VisionResolution {
    if model.supported && !lane_carries {
        nemesis_types::capability::VisionResolution {
            supported: false,
            source: nemesis_types::capability::VisionSource::Lane,
        }
    } else {
        model
    }
}
