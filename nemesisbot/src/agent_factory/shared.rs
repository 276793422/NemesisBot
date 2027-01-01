// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 agent_factory.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

use crate::commands::gateway::shutdown::{terminal_cancel_token, terminal_loop_tick};

/// 路由 config 接线——把 `bindings` / `agents.list` /
/// `session.dm_scope` 映射成生产 [`nemesis_routing::RouteResolver`]。
///
/// 此前四个 config 键只声名未读取（typed round-trip 假活），生产 resolver
/// 一直是 `new_bus` 的硬编码默认（单 main agent、Main scope、空身份链）。
/// 映射语义：config `BindingMatch.guild_id/team_id` 空串 = 无约束（
/// Option None，可落 account 级匹配）；`peer` 原样透传（空串字段的取舍
/// 由 nemesis-routing 自身的语义裁决）；`agents.list` 非空时 `pick_agent`
/// 按其校验/回退默认，空列表 = 保留绑定原始 agent id（与旧行为同形）。
/// 全部键缺省 → resolver 行为与旧硬编码字节一致（零回归）。
pub(super) fn build_route_resolver(cfg: &nemesis_config::Config) -> nemesis_routing::RouteResolver {
    let bindings = cfg
        .bindings
        .iter()
        .map(|b| nemesis_routing::AgentBinding {
            agent_id: b.agent_id.clone(),
            match_channel: b.r#match.channel.clone(),
            match_account_id: b.r#match.account_id.clone(),
            match_peer_kind: b.r#match.peer.as_ref().map(|p| p.kind.clone()),
            match_peer_id: b.r#match.peer.as_ref().map(|p| p.id.clone()),
            match_guild_id: (!b.r#match.guild_id.is_empty()).then(|| b.r#match.guild_id.clone()),
            match_team_id: (!b.r#match.team_id.is_empty()).then(|| b.r#match.team_id.clone()),
        })
        .collect();
    let agents = cfg
        .agents
        .list
        .iter()
        .map(|a| nemesis_routing::AgentDef {
            id: a.id.clone(),
            is_default: a.default,
        })
        .collect();
    nemesis_routing::RouteResolver::new(nemesis_routing::RouteConfig {
        bindings,
        agents,
        dm_scope: cfg.session.dm_scope.clone(),
    })
}

/// （扩展计划）：fallback 链装配（启动路径）——active 模型条目的
/// per-model extra 键 `fallback_to: ["alias-b",...]`（BTreeMap flatten
/// 透传，无需 typed 字段）。本函数只做 config → [`FallbackLevel`] 解析；
/// 装配语义（自引用跳过/单级构造失败 warn 跳过/FallbackProvider 包装或
/// 原样返回主 provider）单点在
/// `nemesis_providers::fallback_provider::assemble_fallback_chain`——运行
/// 期热切路径（nemesis-web models handler）同源消费，两条路径不漂移。
/// `fallback_to` 缺失/全不可用 → 原样返回主 provider（行为与现状字节一致）。
/// BUG-20261216-023 起 pub(crate)：run.rs `--model` 覆盖与项目 loop 热换
/// 两处换装路径同源接线（此前只有启动装配一处包链）。
pub(crate) fn wrap_fallback_chain(
    cfg: &nemesis_config::Config,
    model_name: &str,
    workspace: &std::path::Path,
    primary: Arc<dyn nemesis_providers::router::LLMProvider>,
) -> Arc<dyn nemesis_providers::router::LLMProvider> {
    // BUG-20261216-023：条目查找与查找族口径对齐（get_model_by_model_name
    // 六层：model_name 精确 → model 字段精确 → CI 两层 → bare-suffix 两层）
    // ——旧实现只认 model_name 精确相等，resolver 合法的 model-only 条目
    // （手写 config 形态，无 model_name 键）静默丢链。
    let fallback_aliases: Vec<String> = cfg
        .get_model_by_model_name(model_name)
        .ok()
        .and_then(|m| m.extra.get("fallback_to"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if fallback_aliases.is_empty() {
        return primary;
    }

    let mut levels = Vec::new();
    for alias in &fallback_aliases {
        // 防自引用/重复主条目——链里出现自己只会空转冷却（装配单点另有
        // 同款闸，这里提前跳过免做无谓 resolve）。
        if alias == model_name {
            continue;
        }
        match nemesis_config::resolve_model_config(cfg, alias) {
            Ok(fr) => levels.push(nemesis_providers::fallback_provider::FallbackLevel {
                alias: alias.clone(),
                model: fr.model_name.clone(),
                factory: nemesis_providers::factory::FactoryConfig {
                    proxy: fr.proxy.clone(),
                    stream_mode: fr.stream_mode.clone(),
                    cache_breakpoints: fr.cache_breakpoints,
                    extra_body: fr.extra_body.clone(),
                    llm_ref: format!("{}/{}", fr.provider_name, fr.model_name),
                    api_key: fr.api_key.clone(),
                    api_base: fr.api_base.clone(),
                    workspace: workspace.to_string_lossy().to_string(),
                    connect_mode: fr.connect_mode,
                    protocol: fr.protocol.clone(),
                    timeout_secs: fr.timeout_secs,
                    account_id: String::new(),
                    headers: HashMap::new(),
                },
            }),
            Err(e) => {
                warn!(
                    "[AgentFactory] fallback '{}' resolve failed: {} — 跳过该级",
                    alias, e
                );
            }
        }
    }
    nemesis_providers::fallback_provider::assemble_fallback_chain(model_name, primary, levels)
}

/// （凭据 vault）：Auth 凭据卡的 provider 重建器。持
/// config.json 所在 home 与 workspace；reload 用 **raw JSON patch**（不经
/// typed round-trip——typed save 抹 untyped per-model 键的先例，extra
/// flatten 双保险只护 typed 保存路径，这里根本不走它）+ factory 同源
/// resolve/create + fallback 链包装，与 [`build_agent_loop`] 装配语义一致。
pub(crate) struct ModelProviderReloader {
    pub(super) home: PathBuf,
    pub(super) workspace: PathBuf,
}

impl ModelProviderReloader {
    /// crate 根装配入口（看板本地档执行器 `expert:<slug>` model 覆盖用
    /// ——字段 pub(super) 不可直构，构造统一走本入口，语义与 spawn 闭包
    /// 同源：raw config resolve/create/fallback 链）。
    pub(crate) fn for_home(home: PathBuf, workspace: PathBuf) -> Self {
        Self { home, workspace }
    }

    /// 读 raw config.json（读/解析失败 = Err，诚实上抛）。
    fn read_raw(&self) -> Result<serde_json::Value, String> {
        let s = nemesis_utils::fsutil::read_config_string(self.home.join("config.json"))
            .map_err(|e| format!("读 config.json 失败: {e}"))?;
        serde_json::from_str(&s).map_err(|e| format!("解析 config.json 失败: {e}"))
    }
}

impl nemesis_agent::r#loop::ProviderReloader for ModelProviderReloader {
    fn reload_provider(
        &self,
        model: &str,
        patch_alias: Option<&str>,
    ) -> Result<(Arc<dyn nemesis_agent::r#loop::LlmProvider>, String), String> {
        // 1. raw patch：条目 api_key → `vault:<alias>`（原子写，失败原文件
        // 不动；凭据值本体不进 config——只写引用）。
        if let Some(alias) = patch_alias {
            let mut raw = self.read_raw()?;
            let list = raw
                .get_mut("model_list")
                .and_then(|v| v.as_array_mut())
                .ok_or_else(|| "config.json 无 model_list 数组".to_string())?;
            let entry = list
                .iter_mut()
                .find(|e| {
                    e.get("model").and_then(|m| m.as_str()) == Some(model)
                        || e.get("model_name").and_then(|m| m.as_str()) == Some(model)
                })
                .ok_or_else(|| format!("config.json 无模型条目 `{model}`"))?;
            entry["api_key"] =
                serde_json::Value::String(format!("{}{alias}", nemesis_config::VAULT_PREFIX));
            let pretty = serde_json::to_string_pretty(&raw)
                .map_err(|e| format!("序列化 config.json 失败: {e}"))?;
            nemesis_utils::write_file_atomic(
                &self.home.join("config.json").to_string_lossy(),
                pretty.as_bytes(),
                0o600,
            )
            .map_err(|e| format!("写 config.json 失败: {e}"))?;
        }
        // 2. factory 同源 resolve + create + fallback 链（build_agent_loop
        // 第 1-2 步同款；创建失败 = Some(warn) → Err 诚实上抛，不降级
        // NullProvider——拿 Null 重试必然再吃 Auth 错，纯属烧轮次）。
        let config_path = self.home.join("config.json");
        let cfg = nemesis_config::load_config(&config_path)
            .map_err(|e| format!("load_config 失败: {e}"))?;
        let resolution = nemesis_config::resolve_model_config(&cfg, model)
            .map_err(|e| format!("resolve_model_config(`{model}`) 失败: {e}"))?;
        let factory_cfg = nemesis_providers::factory::FactoryConfig {
            proxy: resolution.proxy.clone(),
            stream_mode: resolution.stream_mode.clone(),
            cache_breakpoints: resolution.cache_breakpoints,
            extra_body: resolution.extra_body.clone(),
            llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
            api_key: resolution.api_key.clone(),
            api_base: resolution.api_base.clone(),
            workspace: self.workspace.to_string_lossy().to_string(),
            connect_mode: resolution.connect_mode,
            protocol: resolution.protocol.clone(),
            timeout_secs: resolution.timeout_secs,
            account_id: String::new(),
            headers: HashMap::new(),
        };
        let (provider, create_warn) =
            nemesis_providers::factory::create_provider_or_null(&factory_cfg);
        if let Some(w) = create_warn {
            return Err(format!("provider 构建失败: {w}"));
        }
        let provider_arc: Arc<dyn nemesis_providers::router::LLMProvider> =
            wrap_fallback_chain(&cfg, model, &self.workspace, provider);
        // 规范模型名随 provider 一并返回（resolve 同源产出）——调用方消费
        // 此名上行 wire，不得用入参别名（`cc/xxx` 形态原样上行会被对端
        // 拒识，BUG-20261130-003）。
        let model_name = resolution.model_name.clone();
        Ok((
            Arc::new(ProviderAdapter::new(provider_arc, model_name.clone())),
            model_name,
        ))
    }
}

/// `agents.small_model` 杂务通道装配单一真相源（2026-11-20 C2 热生效收编）：
/// 别名解析 + provider 构造一步到位。装配期（main 主 loop / spec 项目
/// loop）与热换 resolver 闭包（注入 AgentLoop，config 新代发布时重跑）
/// 共用本函数——改槽语义永不漂移。失败（解析/构造）= warn + `None`
///（调用方诚实跳过/保留旧槽，绝不阻断装配）。
pub(super) fn resolve_small_model_slot(
    cfg: &nemesis_config::Config,
    small_ref: &str,
    workspace: &std::path::Path,
) -> Option<(
    std::sync::Arc<dyn nemesis_agent::r#loop::LlmProvider>,
    String,
)> {
    match nemesis_config::resolve_model_config(cfg, small_ref) {
        Ok(resolution) => {
            let factory_cfg = nemesis_providers::factory::FactoryConfig {
                proxy: resolution.proxy.clone(),
                stream_mode: resolution.stream_mode.clone(),
                cache_breakpoints: resolution.cache_breakpoints,
                extra_body: resolution.extra_body.clone(),
                llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
                api_key: resolution.api_key.clone(),
                api_base: resolution.api_base.clone(),
                workspace: workspace.to_string_lossy().to_string(),
                connect_mode: resolution.connect_mode.clone(),
                protocol: resolution.protocol.clone(),
                timeout_secs: resolution.timeout_secs,
                account_id: String::new(),
                headers: HashMap::new(),
            };
            match nemesis_providers::factory::create_provider(&factory_cfg) {
                Ok(provider) => {
                    let adapter = ProviderAdapter::new(provider, resolution.model_name.clone());
                    Some((std::sync::Arc::new(adapter), resolution.model_name))
                }
                Err(e) => {
                    warn!(
                        "[AgentFactory] agents.small_model '{}': provider create failed ({}); chores fall back to the main model",
                        small_ref, e
                    );
                    None
                }
            }
        }
        Err(e) => {
            warn!(
                "[AgentFactory] agents.small_model '{}' not resolvable ({}); chores fall back to the main model",
                small_ref, e
            );
            None
        }
    }
}

/// 知识库配对双根围栏放行集合（天工系统 v1，2026-11-26）——薄委托
/// [`nemesis_agent::knowledge::KnowledgeHandle::fence_roots`]（**单一真相
/// 源**已下沉到 handle 方法：第四轮横扫 2026-11-27 全局盒写穿透需要第五
/// 消费点 nemesis-web `sandbox.set_network`，lib 拿不到本 pub(crate) 函数；
/// 语义 = boundary.extra_roots（gateway 侧工具围栏）与 executor 通道
/// extra_roots（分离子进程围栏 env 透传，exec_world 注释钦定「开关两侧
/// 围栏同根」）必须同源，杜绝第三处装配漏配对目录（UAT 横扫实录：
/// 主臂 executor channel 只放 workspace、selfbuilt 臂漏双根——同族于
/// code_root 围栏缺口）。
///
/// None → 空集；enabled=false → 空集（功能不存在零放行）；enabled 时
/// 全部 code_root + info_root 排序去重。装配期读一次配置（mtime 缓存）=
/// 重启网关生效。
pub(crate) fn knowledge_fence_roots(
    knowledge: Option<&std::sync::Arc<nemesis_agent::knowledge::KnowledgeHandle>>,
) -> Vec<std::path::PathBuf> {
    knowledge.map(|k| k.fence_roots()).unwrap_or_default()
}

/// checkpoint 扩展根（统一围栏批次 3）——围栏放行根里的**用户工作根**子集：
/// 注册表 `extra_dirs` ∪ 知识库配对双根（`knowledge_fence_roots` 同源）。
/// 消费点只有两处：主 loop（无注册表 extra_dirs，传空切片）与项目 loop
/// （传 `spec.extra_dirs`）；集群 worker / run / acp 臂不接多根快照（显式
/// 不接）。
///
/// **刻意不从 `boundary.extra_roots` 派生（正向枚举，fail-closed）**：围栏
/// 是「模型可以在哪读写」的集合，checkpoint 是「rewind 该把哪些用户工作
/// 文件退回去」的集合——前者还含 Bot 域内部放行根（项目 loop 的
/// `agent_home`、`<ws>/agents/`：人格/记忆/plan/todo/overlay 配置等多会话
/// 共有的运行时属主数据域，且项目 checkpoint store 自身就落
/// `agent_home/checkpoints/` 下）。把围栏根全量喂给快照 = ①自指快照——
/// `add_all` 把本 store 的索引与正在写的影子库扫进自己的 tree，逐 turn
/// 自变永不收敛（空 turn 也落盘、影子库无界增长）；②rewind 强制回滚连坐
/// 其他会话/运行时写的 Bot 域资产。首版实现即踩此坑（门禁全绿后复核装配
/// 才发现：15 项测试全用干净临时根，没覆盖真实装配组成）。日后往
/// `boundary.extra_roots` 新增任何根都**不会**自动进快照——要进必须在此
/// 显式列入（`CheckpointStore::set_extra_roots` 注册闸另有一道自指/主根
/// 内/嵌套丢弃规则兜底）。
pub(super) fn checkpoint_extra_roots(
    user_extra_dirs: &[std::path::PathBuf],
    knowledge: Option<&std::sync::Arc<nemesis_agent::knowledge::KnowledgeHandle>>,
) -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = user_extra_dirs.to_vec();
    roots.extend(knowledge_fence_roots(knowledge));
    roots
}

/// Build SharedToolConfig from shared resources + fresh config.
///
/// Extracted from build_agent_loop so both main and cluster agents
/// share the same tool configuration logic.
///
/// 同时返回 spawn 共享槽（`Arc<OnceLock<SpawnFn>>`）——SharedToolConfig
/// 里那份是克隆，闭包注入必须在 AgentLoop Arc 定型**之后**（Weak 需要
/// Arc::downgrade），所以调用方要保留这份原件做延迟注入。
#[allow(clippy::type_complexity)]
pub(super) fn build_shared_tool_config(
    shared: &Arc<SharedResources>,
    cfg: &nemesis_config::Config,
    model_name: &str,
    knowledge: Option<std::sync::Arc<nemesis_agent::knowledge::KnowledgeHandle>>,
) -> (
    nemesis_agent::SharedToolConfig,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SubagentSteerFn>>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::ContextStatusFn>>,
) {
    let workspace_dir = shared.workspace_dir();

    // spawn 共享槽原件（SharedToolConfig 拿克隆；本原件留给调用方
    // 在 Arc<AgentLoop> 定型后注入 Weak 闭包）。
    let spawn_slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>> =
        Arc::new(std::sync::OnceLock::new());
    // 子代理飞行中驾驶共享槽（项3）——同款原件形态，调用方在
    // Arc<AgentLoop> 定型后经 inject_steer_fn 注入 Weak 闭包。
    let steer_slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SubagentSteerFn>> =
        Arc::new(std::sync::OnceLock::new());
    // 剩余上下文只读观测共享槽（B77）——同款原件形态，调用方在
    // Arc<AgentLoop> 定型后经 inject_context_status_fn 注入 Weak 闭包。
    let context_status_slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::ContextStatusFn>> =
        Arc::new(std::sync::OnceLock::new());

    // off 档 loop 级裁决（2026-12-02 安全档位批）：loop 构造期现读
    // `<home>/config.json` raw——`security.level=off`（或显式 enabled=false）
    // → 本 loop 的安全管线槽（SSRF 宿主）/editor 闸/deny 审计钩子全 None；
    // 非 off → 照旧共享 SharedResources 插件 Arc（切档重启 Agent 即原样
    // 复用，插件不重建）。SharedResources 里的 Arc 不销毁——进程级消费面
    // （出站 DLP 桥等）不受影响（诚实边界见档位计划 §2.2.1）。主 loop /
    // 集群 worker loop / 项目 loop 三路装配共用本函数 = 单点裁决。
    let home_cfg_raw = crate::security::security_setup::read_home_config_raw(&shared.home);
    #[cfg(feature = "security")]
    let loop_security_plugin = if nemesis_config::resolve_security_enabled_raw(
        home_cfg_raw.as_ref(),
    ) {
        shared.security_plugin.clone()
    } else {
        info!(
            "[AgentFactory] security.level=off — this loop's security pipeline/approvals/guardian/SSRF-host/editor-gate/deny-audit disabled (agent-restart semantics)"
        );
        None
    };
    // 工作区围栏档位联动（off 档批 PLAN §2.3）：显式键照读；缺席 →
    // `level != Off`（off 档缺省放开围栏，其余档缺席 true = 现状不变）。
    // typed bool 无法区分「缺席/显式 true」——「键缺席可观测」纪律，
    // 生产消费点必须走 raw resolver（executor 同款）。
    let restrict_to_workspace =
        nemesis_config::resolve_restrict_to_workspace_raw(home_cfg_raw.as_ref());

    // editor 开关（Full Access）围栏闸：文件围栏与 exec 族围栏共用同一把
    // 闸（fence_gate 闭包内部委托 evaluate，与 pipeline 层同源同判）——
    // 修复 editor 开关 × 工具层围栏两层不认账。写删族臂管界外写放行，
    // 读族臂管 Full Access 整体放行（exec 族走这条臂）。无 security
    // feature / auditor 缺席 = None = 围栏旧行为。off 档 loop 级裁决：
    // 消费 loop_security_plugin（None 时闸随管线一起关）。
    #[cfg(feature = "security")]
    let editor_gate = loop_security_plugin
        .as_ref()
        .and_then(|p| p.auditor().editor_access())
        .map(|e| e.fence_gate());
    #[cfg(not(feature = "security"))]
    let editor_gate = None::<std::sync::Arc<dyn Fn(&str, bool) -> bool + Send + Sync>>;

    // deny 拦截审计钩子（2026-11-20 危险闸）：exec 词表命中落 Merkle
    // 审计链——工具层拦截此前无痕（8 层放行无记录 + 工具层纯 Err 返回，
    // 用户查不到「谁拦的」）。estop 审计钩子同款直记先例
    // （append_direct_audit_event；链未启用/追加失败 = None，内部已
    // warn + 工具层 WARN 恒在场，此处 debug 兜底）。target 只落命令前
    // 200 字符预览（deny_reject 已截断，凭据扫描在 8 层照常覆盖命令
    // 全文，审计面无绕过新语义）。
    #[cfg(feature = "security")]
    let deny_audit_hook: Option<nemesis_agent::loop_tools::DenyAuditHook> = loop_security_plugin
        .as_ref()
        .map(|plugin| {
            let plugin = std::sync::Arc::clone(plugin);
            std::sync::Arc::new(move |command: &str, rule: &str| {
                let reason = format!("deny rule '{rule}' hit（危险命令词表拦截，已拒绝执行）");
                if plugin
                    .append_direct_audit_event(
                        "exec",
                        "exec",
                        "agent",
                        "tool_layer",
                        command,
                        "deny",
                        &reason,
                    )
                    .is_none()
                {
                    tracing::debug!(
                        "[AgentFactory] exec-deny audit event not recorded (chain disabled or append failed); tracing fallback only"
                    );
                }
            }) as nemesis_agent::loop_tools::DenyAuditHook
        });
    #[cfg(not(feature = "security"))]
    let deny_audit_hook = None::<nemesis_agent::loop_tools::DenyAuditHook>;

    // 知识库重定向（天工系统 v1，2026-11-26）围栏放行根（PLAN 决策 11
    // 实现形态）：塞 boundary.extra_roots——restrict=true 下知识库镜像
    // 路径与项目目录本身经现成多根机制放行，围栏代码零改动。
    // code_root 放行（UAT 横扫 2026-11-26 修正）：overlay 本地优先臂
    // 「本地有三件套 → 本地生效」要求 code_root 可读——初版只放行
    // info_root，主对话 + restrict=true + 外部 code_root 形态下本地臂被
    // 围栏 access denied（真实链路 UAT 轮 4 实证），overlay 承诺虚假。
    // 配对声明 = 用户明确「agent 为此项目工作」的意志，整树放行与项目
    // loop 围栏根=项目目录同语义（PLAN 决策 11 原文「联动 projects.add_dir
    // 进项目目录列表」的本质；项目会话砍除后联动语境落到主对话装配面）。
    // Arc 注册期烧入 = **重启网关生效**（UI 注明）；重定向与声明即时生效。
    // 构造逻辑单一真相源 = knowledge_fence_roots（executor 分离子进程
    // 围栏同源消费，两侧围栏同根）。
    let knowledge_extra_roots = knowledge_fence_roots(knowledge.as_ref());

    let config = nemesis_agent::SharedToolConfig {
        workspace: Some(workspace_dir.to_string_lossy().to_string()),
        // bot 域产物根：None = 回落 workspace。本装配器的 gateway /
        // run / 集群 worker 调用方 workspace 本就是主 ws（bot 自有域），
        // 回落即正确；ACP 形态 workspace 是编辑器 cwd，主装配臂在
        // main.rs 覆盖为 bot 资产根、项目 loop 装配臂在 spec.rs 显式
        // 覆盖为主 workspace（截图 temp / web_fetch spill 不得落用户
        // 工作树——数据归属视角）。
        bot_artifacts_root: None,
        // 文件工具工作区边界（write/edit/append 纵深
        // 防御，不单靠安全 8 层管线）；开关走围栏档位联动
        // resolver（显式键照读、缺席按档位——off 档缺省放开）。
        workspace_boundary: Some(Arc::new(nemesis_agent::loop_tools::WorkspaceBoundary {
            root: workspace_dir.clone(),
            restrict: restrict_to_workspace,
            extra_roots: knowledge_extra_roots,
            // editor 开关（Full Access）闸：界外即将拒绝的分支先问一次
            // （热生效，与审批层同一开关同一判定）。
            editor_gate,
            // 目标系统文件保护（D-Q3 创建者二分；goals feature 裁剪 = None）。
            goals_guard: crate::goals::goals_engine::workspace_goals_guard(&workspace_dir),
            // 审计面日志树保护：主 workspace 装配开启（logs/ 是系统观测面，
            // agent 工具写删族不得触碰）。
            protect_log_tree: true,
            // 实例治理配置树保护（BUG-20261213-049）：主 workspace 装配开启
            // （config/ 治理 agent 自身权限，文件工具写删族不得触碰）。
            protect_config_tree: true,
            protect_overlay_config: None,
            read_extra_roots: Vec::new(),
        })),
        // F2 睡眠累计预算（等待事件化计划 2026-12-02）：本装配器覆盖的
        // 形态（主 loop / 对话组 / 集群 worker / run/acp headless）默认
        // 无界（用户交互场景 sleep 合法）——预算闸只由 worker 专属装配臂
        // 覆盖（集群 worker 臂在 cluster.rs 依 board.worker 配置改写本
        // 字段；项目 loop 臂在 spec.rs 同款）。
        sleep_budget: None,
        // 知识库重定向句柄（read/write/edit/multiedit 四文件工具接线；
        // None = 功能不存在，行为与引入前一致）。实体相关：调用方决定
        // （main/selfbuilt 传 Some，集群 worker/项目 loop 传 None）。
        knowledge,
        // todowrite tool — workspace storage + TodoUpdated
        // broadcast（与 ToolEventHook 共用同一 sender；gateway 建、
        // web pump 消费）。
        todo: Some(nemesis_agent::loop_tools::TodoToolConfig {
            workspace: workspace_dir,
            event_tx: shared.agent_event_tx.clone(),
        }),
        cron_service: Some(shared.cron_service.clone()),
        forge_executor: shared.forge_executor.clone(),
        forge: shared.forge.clone(),
        #[cfg(feature = "memory")]
        memory_executor: {
            // 会话资产区（2026-11-12，拍板「只在分叉时分叉」）：注入 fork
            // 独立域解析器——fork 产物会话（meta 血缘 + home 绑定）的
            // memory_* 四工具读写 `<home>/memory/memory_vector`，其余会话
            // 回落主域（行为零变化）。homes_root = 主 workspace（对话组
            // 会话的 home 树根；manager 构造/config 路径同 spec.rs 项目臂）。
            let homes_root = shared.workspace_dir().to_path_buf();
            let shared_for_domains = shared.clone();
            shared.memory_manager.as_ref().map(move |mgr| {
                let exec = nemesis_memory::memory_tools::MemoryToolExecutor::new(mgr.clone())
                    .with_session_domain_resolver(Arc::new(move |session_key| {
                        let dir = nemesis_agent::session_home::resolve_session_memory_domain(
                            &homes_root,
                            session_key,
                        )?;
                        memory_manager_for_data_dir(&shared_for_domains, &dir)
                    }));
                Arc::new(exec)
            })
        },
        #[cfg(not(feature = "memory"))]
        memory_executor: None,
        skills_loader: shared.skills_loader.clone(),
        skills_registry: shared.skills_registry.clone(),
        web_search: {
            let web = &cfg.tools.web;
            let any_enabled = web.brave.enabled || web.duckduckgo.enabled || web.perplexity.enabled;
            if any_enabled {
                Some(nemesis_agent::loop_tools::WebSearchConfig {
                    // vault：api_key 支持 vault:/env:/yaml: 引用。
                    brave_api_key: if web.brave.api_key.is_empty() {
                        None
                    } else {
                        Some(crate::common::resolve_secret_or_empty(
                            &web.brave.api_key,
                            "tools.web.brave.api_key",
                        ))
                    },
                    brave_max_results: web.brave.max_results.max(1) as usize,
                    brave_enabled: web.brave.enabled,
                    duckduckgo_max_results: web.duckduckgo.max_results.max(1) as usize,
                    duckduckgo_enabled: web.duckduckgo.enabled,
                    // vault：api_key 支持 vault:/env:/yaml: 引用。
                    perplexity_api_key: if web.perplexity.api_key.is_empty() {
                        None
                    } else {
                        Some(crate::common::resolve_secret_or_empty(
                            &web.perplexity.api_key,
                            "tools.web.perplexity.api_key",
                        ))
                    },
                    perplexity_max_results: web.perplexity.max_results.max(1) as usize,
                    perplexity_enabled: web.perplexity.enabled,
                })
            } else {
                None
            }
        },
        spawn: Some(nemesis_agent::loop_tools::SpawnConfig {
            default_model: model_name.to_string(),
            max_concurrent: 4,
            // spawn 深度上限走 config（agents.subagent.max_depth，默认 1）。
            max_depth: cfg.agents.subagent.max_depth,
        }),
        // spawn 共享槽——factory 在 Arc<AgentLoop> 定型后注入
        // Weak<AgentLoop> 闭包（见 build_agent_loop 尾部 inject_spawn_fn）。
        spawn_slot: Some(spawn_slot.clone()),
        // 子代理飞行中驾驶共享槽（项3）——同款延迟注入（inject_steer_fn）。
        steer_slot: Some(steer_slot.clone()),
        // 剩余上下文只读观测共享槽（B77）——同款延迟注入
        // （inject_context_status_fn）。集群 worker 调用方显式置 None
        // （不注入 = 工具缺席，能力缺席=工具缺席家族纪律）。
        context_status_slot: Some(context_status_slot.clone()),
        // 专家子代理名册（2026-11-13）：SharedResources.experts 建档后
        // 注入（SpawnTool list/预检消费）；None = 无专家面（list 诚实
        // 空名册 / 点名诚实报错——集群 loop、测试构建缺省）。
        experts: shared.experts.as_ref().map(|s| s.handle()),
        cluster_rpc: None, // Registered separately with call_fn
        workflow_engine: shared.workflow_engine.clone(),
        approval_manager: Some(shared.approval_slot.clone()),
        // question 工具 broker 槽（gateway 晚填 WebQuestionBroker）。
        question_broker: Some(shared.question_slot.clone()),
        // /：install_skill 工具审批门槽（gateway
        // 晚填 LateWebSkillsGate；headless 形态槽内恒 None = 无审批面直装）。
        skills_install_gate_slot: Some(shared.skills_install_gate_slot.clone()),
        // present_plan 默认不注册——主 loop / 项目 loop 的
        // builder 持 PlanPresentHandle 后覆写（plan 模式语义只在那两处可达；
        // 集群 loop 恒 None）。
        plan_present: None,
        // present_files 默认不注册——主 loop / 项目 loop 的
        // builder 注入交付物桶后覆写；集群 loop 恒 None（B 端 worker 的
        // 文件路径在 A 端用户文件系统上不存在，交付卡必是幽灵条目）。
        turn_deliverables: None,
        skills_manage_approval: cfg
            .skills
            .as_ref()
            .map(|s| s.manage_approval)
            .unwrap_or(false),
        // BUG-20261204-044：install_skill 工具面的主配置 skills 安全策略
        // 快照（allow_unsigned/版本龄）。None（config 无 skills 段）= 工具
        // 缺省放行，与接线前行为一致。
        skills_install_policy: cfg.skills.as_ref().map(|s| {
            nemesis_agent::loop_tools::SkillsInstallPolicy {
                allow_unsigned: s.allow_unsigned,
                min_age_days: s.min_age_days,
                min_age_policy: s.min_age_policy.clone(),
            }
        }),
        // (half): opt-in claude_code delegation tool.
        claude_code_tool_enabled: cfg.agents.claude_code_tool.enabled,
        claude_code_tool_timeout_secs: cfg.agents.claude_code_tool.timeout_secs,
        claude_code_tool_permission_mode: cfg.agents.claude_code_tool.permission_mode.clone(),
        // (other half): opt-in codex delegation tool.
        codex_tool_enabled: cfg.agents.codex_tool.enabled,
        codex_tool_timeout_secs: cfg.agents.codex_tool.timeout_secs,
        codex_tool_sandbox: cfg.agents.codex_tool.sandbox.clone(),
        // opt-in read-only LSP tool (further gated by a PATH
        // probe at registration — see register_shared_tools).
        lsp_tool_enabled: cfg.agents.lsp_tool.enabled,
        lsp_tool_timeout_secs: cfg.agents.lsp_tool.timeout_secs,
        lsp_tool_idle_secs: cfg.agents.lsp_tool.idle_secs,
        // hand the shared LSP manager to the tool so the
        // gateway's graceful shutdown can close every language-server session
        // (see SharedResources.lsp_manager).
        #[cfg(feature = "lsp")]
        lsp_manager: Some(shared.lsp_manager.clone()),
        // SSRF guard host for web_fetch's per-hop redirect
        // re-check (same plugin the gateway's Layer-6 pipeline uses).
        // off 档 loop 级裁决：None = 宿主随管线一起关（web_fetch 无
        // per-hop 重定向复核——off 是用户显式全关意志）。
        #[cfg(feature = "security")]
        security: loop_security_plugin,
        #[cfg(not(feature = "security"))]
        security: None,
        // background process trio — gateway-level registry
        // singleton (survives agent restarts, kills residual children on drop).
        background_registry: Some(Arc::clone(&shared.background_registry)),
        // exec 执行中输出流（2026-11-08）：与 ToolEventHook 同一
        // broadcast——exec 排水 tee 的 ToolOutput 事件经 web pump 默认
        // tool_event 路径到 Dashboard。None（headless 形态）= exec 旧行为。
        exec_output_tx: shared.agent_event_tx.clone(),
        // exec timeout 上限（2026-11-08 config 化）：`tools.exec.
        // max_timeout_secs`（0/缺省 = 600 旧行为；>0 部署主权上限）。
        exec_max_timeout_secs: (cfg.tools.exec.max_timeout_secs > 0)
            .then_some(cfg.tools.exec.max_timeout_secs),
        // 2026-11-06：硬件总线工具（i2c/spi）注册总闸（`tools.hardware`
        // 段 `enabled` 键，默认关）。
        hardware_tools_enabled: cfg.tools.hardware.enabled,
        // （2026-12-07 中途回复接线批）message 工具注册总闸
        // （`tools.message` 段 `enabled` 键，默认关——默认部署工具不注册，
        // 模型不可见；中途回复能力显式开）。
        message_tools_enabled: cfg.tools.message.enabled,
        // （三批合并）：GPIO/I2C 地址白名单（config
        // `tools.hardware` 段；空段列表 = 内置默认 0x08-0x77）。
        hardware_policy: Some(Arc::new(nemesis_tools::hardware::HardwarePolicy {
            i2c_allow_ranges: cfg.tools.hardware.i2c_allow_ranges.clone(),
            i2c_deny_ranges: cfg.tools.hardware.i2c_deny_ranges.clone(),
        })),
        // exec deny 自定义词表（config `tools.exec` 段；2026-11-08
        // 接线激活——装配期一次读，重启才变。语义见 SharedToolConfig
        // 字段注：开关开+词表非空=自定义词表，其余=内置默认词表）。
        exec_deny_custom_enabled: cfg.tools.exec.enable_deny_patterns,
        exec_deny_custom_patterns: cfg.tools.exec.custom_deny_patterns.clone(),
        // deny 审计钩子（2026-11-20 危险闸）：SecurityPlugin 在场时构造
        // （落审计链）；None = security feature 裁剪/插件缺席 = 只 WARN。
        deny_audit_hook,
        // exec 热读源（2026-11-20 C4 热生效语义）：gateway home 的
        // config.json——ExecTool 消费点现读 `tools.exec` 段，改键下次
        // 执行即生效（无需重启）。上方两字段退化为首次快照前的兜底；
        // executor 分离子进程不带本字段 = 构造期值旧行为（per-call
        // 子进程每次装配本就读新 config，无热读必要）。
        exec_config_path: Some(shared.home.join("config.json")),
        // workspace 写租约（`agents.lease_enabled` 默认开）——
        // 装配期消费：Some = register_shared_tools 把写类工具换成租约守
        // 卫包装（跨主 loop / 项目 loop / executor 子进程互斥写）。持
        // 有者名带进程 PID，前端 system.lease_status 展示。
        workspace_lease: if cfg.agents.lease_enabled {
            Some(Arc::new(
                nemesis_agent::workspace_lease::WorkspaceLease::new(
                    &shared.workspace_dir(),
                    &format!("gateway:pid:{}", std::process::id()),
                ),
            ))
        } else {
            None
        },
    };
    (config, spawn_slot, steer_slot, context_status_slot)
}

/// 把「复用主 loop 跑 detached 轮次」的闭包注入 spawn 共享槽。
///
/// 捕获 `Weak<AgentLoop>`（计划原文写“捕获 Arc”——实现层偏离：Arc 直捕
/// 会成环 AgentLoop→tools→SpawnTool→slot→closure→AgentLoop 永久泄漏；
/// Weak 升级失败时诚实报错）。v1 边界：`model`/`channel`/`chat_id`/
/// `agent_id` 仅信息性（detached 轮次继承主 loop 的模型与 tier，子代理
/// 输出作为 tool 结果回灌、不走 channel 投递）；`DetachedOpts` 全默认
/// （再加 readonly/full 工具档）。
///
/// `bus` 用于后台路径的任务完成回灌——`background=true` 时闭包侧
/// `tokio::spawn` 包住 run_detached 并立即返回 `__BG_SPAWN__:{task_id}`
/// marker（loop 侧见 marker 后存续行快照 + 中间消息收尾回合）；任务完成
/// 后向 bus 发布 `subagent_continuation:{task_id}`（gate_inbound 拦截 →
/// dispatch_continuation → handle_cluster_continuation 全复用）。bus 在
/// 任意时刻可发布（不依赖注入时序、不 cluster 门控）——适配器 start()
/// 先建 inbound 通道后起步 loop，回灌消息经 bridge 正常入站；agent 重启
/// 窗口期发布（bridge 未挂）由 broadcast 无订阅者丢弃 + 启动期诚实丢失
/// 注入兜底（见 adapters.rs）。
///
/// `experts`（专家子代理，2026-11-13）：Some = 第 11 参 `expert` 点名时
/// 经 ExpertsHandle 解析（提示词整体替换主人格 + 可选模型覆盖）；None +
/// 非空 expert = 诚实 Err（本 loop 无专家面）。专家预检（含模式策略/
/// 降级分流）在 SpawnTool，执行面解析在此闭包——两条路径同一 handle
/// 同源。
/// 第 12 参 `prompt`（2026-11-13 自动降级第二跳）：非空 = 自拟提示词
/// ad-hoc 派发（`agent_id=expert:ad-hoc`、model 空 = 主模型），与专家
/// 派发同构同管线（无新旁路）；与 `expert` 互斥（SpawnTool 预检）。
/// `reloader`：专家模型覆盖的 provider 解析器（factory 同源
/// reload_provider；纯数据件，与 loop provider 重建器同构造）。
/// 专家 model 别名解析失败：degrade 策略开 = **回落主模型照跑专家
/// 提示词**（提示词是价值本体，引擎坏不停车）+ 结果尾部注记 + WARN；
/// 策略关 = 现行为诚实 Err（派发语义不变形）。
#[allow(clippy::too_many_arguments)]
pub(super) fn inject_spawn_fn(
    loop_arc: &Arc<nemesis_agent::r#loop::AgentLoop>,
    spawn_slot: &Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
    bus: &Arc<nemesis_bus::MessageBus>,
    // 件2：SubagentStart/Stop 事件源（None = 无桥，不发事件——集群/裸构建）。
    cc_bridge: Option<std::sync::Arc<nemesis_agent::cc_hooks::CcHookBridge>>,
    // 专家子代理（None = 本 loop 无专家面）。
    experts: Option<nemesis_agent::loop_tools::ExpertsHandle>,
    // 专家模型覆盖解析器。
    reloader: std::sync::Arc<ModelProviderReloader>,
) {
    // loop 侧镜像共享槽（client_spawn / WSAPI chat.spawn 消费同一闭包）。
    loop_arc.set_spawn_slot(spawn_slot.clone());
    let weak = Arc::downgrade(loop_arc);
    let bus = bus.clone();
    let experts = experts.clone();
    let reloader = reloader.clone();
    let _ = spawn_slot.set(Arc::new(
        move |agent_id: &str,
              task: &str,
              _model: &str,
              _channel: &str,
              chat_id: &str,
              tools_profile: &str,
              depth: usize,
              background: bool,
              role: &str,
              parent_session_key: &str,
              expert: &str,
              prompt: &str,
              parent_root: &str| {
            let weak = weak.clone();
            let bus = bus.clone();
            // SpawnFn 的 Future 是 'static——&str 参数先拷贝成 owned。
            let agent_id = agent_id.to_string();
            let task = task.to_string();
            let tools_profile = tools_profile.to_string();
            let role_owned = role.to_string();
            // 子代理可见性：连接级 chat_id（`web:{connId}`，泵按它回推
            // 父会话房间）+ 父会话键（注册表台账 + 后台回灌路由信号）。
            let chat_id = chat_id.to_string();
            let parent_session_key = parent_session_key.to_string();
            // 所有权血统（2026-11-28 堵洞①）：父根会话键透传给子代理
            // RequestContext（套娃继承；子代理开的浏览器父会话同权关闭）。
            let parent_root = parent_root.to_string();
            // 专家点名（"" = 默认子代理，旧路径字节不变）；克隆进 async 块。
            let expert = expert.trim().to_string();
            // 自拟提示词（"" = 非降级流；非空 = ad-hoc 派发，见上注）。
            let prompt = prompt.trim().to_string();
            // 显式角色覆盖（"" = 自动 → 沿用档位推导；非空 = 已过
            // from_slug 校验的 slug，直接转角色）。解析在闭包内做（&str
            // 参数不可跨 'static 边界）。
            let explicit_role = nemesis_agent::prompt::SubagentRole::from_slug(role);
            // Fn 闭包不能把捕获 move 进 async 块——每次调用 clone 进去。
            let cc_bridge = cc_bridge.clone();
            let experts = experts.clone();
            let reloader = reloader.clone();
            // 件2：SubagentStart/Stop 的 payload 素材（两路径共用；后台路径
            // 再 clone 进 spawn 任务）。expert 模式下 agent_id 在解析后改写
            // （mut：`expert:{slug}` 注册表可见性）。
            let mut info = nemesis_agent::cc_hooks::SubagentInfo {
                agent_id,
                task,
                depth,
                background,
                tools_profile,
                loop_kind: "main",
                // 会话圈定锚点：子代理继承父会话——圈定到本会话的
                // SubagentStart/Stop 钩子照常触发。
                session_key: parent_session_key.clone(),
            };
            Box::pin(async move {
                // 档位 → 白名单（readonly 缺省；full 不设限）。SpawnTool
                // 侧已校验过，这里再拦一次（防御纵深，闭包是唯一映射点）。
                let allowed_tools = match nemesis_agent::loop_tools::detached_tools_for_profile(
                    &info.tools_profile,
                ) {
                    Ok(a) => a,
                    Err(e) => return Err(e),
                };
                // 专家解析（2026-11-13）：非空 expert → ExpertsHandle 解析
                //（停用/空提示词诚实拒绝，文案自带在册名单）。提示词整体
                // 替换主人格 + 可选模型覆盖。SpawnTool 预检只验存在，这里
                // 二次解析取产品（两读同源 ExpertsStore，无缓存无漂移）。
                // 非空 prompt（expert 为空，互斥由 SpawnTool 预检保证）=
                // 自拟提示词 ad-hoc 派发——ExpertDispatch 同构消费
                //（agent_id=expert:ad-hoc、role=None、提示词整体替换、
                // model 空 = 主模型），与专家派发同一管线零新旁路。
                // 2026-11-30 构造级强制：ad-hoc 同走 fenced()——主 agent
                // 自拟的提示词同样被围栏罩住（同风险类，正向收紧）。
                let expert_dispatch = if !expert.is_empty() {
                    match &experts {
                        Some(h) => Some((h.resolve)(&expert)?),
                        None => {
                            return Err(format!(
                                "experts are not configured on this loop (requested '{expert}')"
                            ))
                        }
                    }
                } else if !prompt.is_empty() {
                    Some(nemesis_agent::loop_tools::ExpertDispatch::fenced(
                        "ad-hoc".to_string(),
                        "ad-hoc".to_string(),
                        prompt.clone(),
                        String::new(),
                    ))
                } else {
                    None
                };
                // 专家模型覆盖：非空 model = factory 同源 provider 解析
                //（reload_provider：raw config resolve/create/fallback 链）。
                // 解析失败分流（2026-11-13）：degrade 策略开 = 回落主模型
                // 照跑专家提示词 + 尾注记（提示词是价值本体，引擎坏不停
                // 车——长任务无人值守不因别名笔误停车）；策略关 = 现行为
                // 诚实 Err（派发语义不变形）。
                let (expert_model_swap, degrade_note) =
                    match expert_dispatch.as_ref().map(|d| d.model.trim()) {
                        Some(m) if !m.is_empty() => {
                            match nemesis_agent::r#loop::ProviderReloader::reload_provider(
                                reloader.as_ref(),
                                m,
                                None,
                            ) {
                                // 规范名（strip 前缀后的 wire 名）来自 resolve
                                // 同源——pair 里不能放入参别名（带厂商前缀的
                                // 别名原样上行会被对端拒识，BUG-20261130-003）。
                                Ok((provider, canonical)) => {
                                    (Some((provider, canonical)), String::new())
                                }
                                Err(e) => {
                                    let degrade = experts
                                        .as_ref()
                                        .map(|h| (h.policy)().degrade)
                                        .unwrap_or(false);
                                    if degrade {
                                        tracing::warn!(
                                            expert = %expert,
                                            model = %m,
                                            error = %e,
                                            "[spawn] expert model alias failed to resolve; degrading to the main model (agents.experts.degrade=true)"
                                        );
                                        (None, format!("\n\n[Note: the expert's model '{m}' failed to load ({e}); this sub-agent ran with the default model instead.]"))
                                    } else {
                                        return Err(e);
                                    }
                                }
                            }
                        }
                        _ => (None, String::new()),
                    };
                // 专家派发的注册表可见性：agent_id 改写 `expert:{slug}`
                //（子代理面板台账一眼分清专家子代理与普通子代理；两条
                // 路径的 SubagentBegin / 事件 payload 都从这里取值）。
                if let Some(d) = &expert_dispatch {
                    info.agent_id = format!("expert:{}", d.slug);
                }
                if !background {
                    let agent_loop = weak
                        .upgrade()
                        .ok_or_else(|| "agent loop is gone (shutdown in progress)".to_string())?;
                    // 件2：SubagentStart（exit 2 / JSON block = 拒绝 spawn，
                    // 已裁决；`?` 把阻断文案作 SpawnFn 的 Err 上抛）。
                    if let Some(bridge) = &cc_bridge {
                        bridge.dispatch_subagent_start(&info).await?;
                    }
                    tracing::debug!(
                        agent_id = %info.agent_id,
                        task_len = info.task.len(),
                        tools_profile = %info.tools_profile,
                        depth,
                        "[SpawnTool] running detached sub-agent (G0/G1/G2)"
                    );
                    // 子代理可见性：入册 + 挂取消令牌。会话键与注册表 id
                    // 同键（`subagent:{uuid}`，详情视图按 session_key join
                    // chat_event_log 环）；origin 按 agent_id 区分（client=
                    // 客户端手动派发，其余=模型自主 spawn）。
                    let registry_id = nemesis_agent::r#loop::AgentLoop::detached_session_key(None);
                    let cancel_token = Arc::new(tokio_util::sync::CancellationToken::new());
                    nemesis_agent::subagent_registry::global().begin(
                        nemesis_agent::subagent_registry::SubagentBegin {
                            id: registry_id.clone(),
                            parent_session_key: parent_session_key.clone(),
                            parent_chat_id: chat_id.clone(),
                            origin: if info.agent_id == "client" {
                                "client_spawn"
                            } else {
                                "model_spawn"
                            }
                            .to_string(),
                            agent_id: info.agent_id.clone(),
                            task: info.task.clone(),
                            role: role_owned.clone(),
                            tools_profile: info.tools_profile.clone(),
                            depth,
                            background: false,
                            loop_origin: "main".to_string(),
                            bg_task_id: None,
                        },
                    );
                    nemesis_agent::subagent_registry::global()
                        .attach_token(&registry_id, cancel_token.clone());
                    let result = agent_loop
                        .run_detached(
                            &info.task,
                            nemesis_agent::r#loop::DetachedOpts {
                                allowed_tools,
                                // 子代理深度（父深度 + 1，已过 max_depth 检查）
                                // 写到子 instance，供其 dispatch 再触发深度检查。
                                depth,
                                // prompt-pack pro：readonly 档 → 侦察员角色。
                                // 显式角色优先，缺省回落档位推导。专家派发 =
                                // 提示词整体替换，角色叠加无意义 → None。
                                role: if expert_dispatch.is_some() {
                                    None
                                } else {
                                    explicit_role.or_else(|| {
                                        nemesis_agent::loop_tools::detached_role_for_profile(
                                            &info.tools_profile,
                                        )
                                    })
                                },
                                // 专家系统提示词（整体替换主人格；None =
                                // 默认子代理旧行为字节不变）。
                                system_prompt: expert_dispatch
                                    .as_ref()
                                    .map(|d| d.prompt()),
                                // 专家模型覆盖（ready-made (provider, 模型名)；
                                // None = 主模型字节不变）。
                                model_swap: expert_model_swap.as_ref(),
                                // 子代理可见性：会话键/注册表 id 同键；取消
                                // 令牌直达执行链（注册表 cancel 面）。
                                session_key_override: Some(registry_id.clone()),
                                // v3 批次 3：报文归因随父会话——合成
                                // ConversationStart 用父键路由，LLM 报文落
                                // 父会话 home/llm/ 的 `_subagent` 轮目录。
                                log_session_key: Some(parent_session_key.clone()),
                                cancel_token: Some(cancel_token.clone()),
                                registry_id: Some(registry_id.clone()),
                                // 所有权血统（堵洞①）：子代理 root 盖父 root。
                                root_session_key: Some(parent_root.as_str()),
                                ..Default::default()
                            },
                        )
                        .await;
                    // 件2：SubagentStop（观察型）。前台无独立「取消」内核信号
                    // （estop 在 spawn 前拦截；upgrade 失败在 Start 前短路），
                    // Ok=completed / Err=failed 两态，Err 摘录随 payload。
                    if let Some(bridge) = &cc_bridge {
                        let outcome = if result.is_ok() {
                            "completed"
                        } else {
                            "failed"
                        };
                        bridge
                            .dispatch_subagent_stop(
                                &info,
                                outcome,
                                result.as_ref().err().map(String::as_str),
                            )
                            .await;
                    }
                    // 模型别名坏降级（2026-11-13）：成功结果尾部附注记
                    //（模型/用户都能看到引擎回落事实；失败路径本就是 Err
                    // 无需注记）。
                    return match result {
                        Ok(text) if !degrade_note.is_empty() => Ok(format!("{text}{degrade_note}")),
                        other => other,
                    };
                }

                // 后台路径：tokio::spawn 包住 run_detached，本调用立即
                // 返回 marker。task_id 取号走 loop_continuation 单一真相源
                // next_bg_spawn_task_id（BUG-20261123-014：曾与本文件各自的
                // per-file 计数器同毫秒等值碰撞 → bg_park 槽覆盖串台；
                // 前缀与恢复端 list_bg_spawn_pending_sync 统一定义）。
                // 件2：SubagentStart 在任务真正 spawn 前发（拒绝则不产生
                // marker / 不 spawn 任务）。
                if let Some(bridge) = &cc_bridge {
                    bridge.dispatch_subagent_start(&info).await?;
                }
                let task_id = nemesis_agent::loop_continuation::next_bg_spawn_task_id();
                let bg_agent_id = info.agent_id.clone();
                let bg_task = info.task.clone();
                let bg_profile = info.tools_profile.clone();
                let bg_task_id = task_id.clone();
                let bg_bridge = cc_bridge.clone();
                let bg_info = info.clone();
                // 子代理可见性：后台任务在 marker 返回**前**入册
                // （列表立即可）+ 挂取消令牌（注册表「终止」直达执行链）。
                // 会话键与注册表 id 同键（详情视图 join chat_event_log 环）。
                let bg_registry_id = nemesis_agent::r#loop::AgentLoop::detached_session_key(None);
                let bg_cancel_token = Arc::new(tokio_util::sync::CancellationToken::new());
                nemesis_agent::subagent_registry::global().begin(
                    nemesis_agent::subagent_registry::SubagentBegin {
                        id: bg_registry_id.clone(),
                        parent_session_key: parent_session_key.clone(),
                        parent_chat_id: chat_id.clone(),
                        origin: if info.agent_id == "client" {
                            "client_spawn"
                        } else {
                            "model_spawn"
                        }
                        .to_string(),
                        agent_id: info.agent_id.clone(),
                        task: info.task.clone(),
                        role: role_owned.clone(),
                        tools_profile: info.tools_profile.clone(),
                        depth,
                        background: true,
                        loop_origin: "main".to_string(),
                        bg_task_id: Some(bg_task_id.clone()),
                    },
                );
                nemesis_agent::subagent_registry::global()
                    .attach_token(&bg_registry_id, bg_cancel_token.clone());
                // park 信箱注册（2026-11-19 spawn park 化）：先于
                // tokio::spawn——完成回灌（deliver）只可能晚于本行，杜绝
                // 「完成先到、park 未挂」竞态（该竞态会双丢：快照未存 +
                // slot 未挂，完成帧无处落地）。
                nemesis_agent::bg_park::global().register(
                    &bg_task_id,
                    &parent_session_key,
                    &chat_id,
                );
                let bg_parent_session_key = parent_session_key.clone();
                tokio::spawn(async move {
                    let result = match weak.upgrade() {
                        Some(agent_loop) => {
                            tracing::debug!(
                                agent_id = %bg_agent_id,
                                task_len = bg_task.len(),
                                tools_profile = %bg_profile,
                                depth,
                                task_id = %bg_task_id,
                                "[SpawnTool] background sub-agent started (G4)"
                            );
                            agent_loop
                                .run_detached(
                                    &bg_task,
                                    nemesis_agent::r#loop::DetachedOpts {
                                        // 后台任务沿用派生前已过检查的同一深度
                                        //（语义：后台化不另计深度）。
                                        allowed_tools,
                                        depth,
                                        // prompt-pack pro：readonly 档 → 侦察员角色。
                                        // 显式角色优先，缺省回落档位推导。专家派发
                                        // 同前台：提示词整体替换，角色叠加无意义。
                                        role: if expert_dispatch.is_some() {
                                            None
                                        } else {
                                            explicit_role.or_else(|| {
                                                nemesis_agent::loop_tools::detached_role_for_profile(
                                                    &info.tools_profile,
                                                )
                                            })
                                        },
                                        // 专家系统提示词 + 模型覆盖（与前台同源）。
                                        system_prompt: expert_dispatch
                                            .as_ref()
                                            .map(|d| d.prompt()),
                                        model_swap: expert_model_swap.as_ref(),
                                        // 子代理可见性：会话键/注册表 id 同键；
                                        // 取消令牌直达执行链；完成状态自动收尾。
                                        session_key_override: Some(bg_registry_id.clone()),
                                        // v3 批次 3：后台子代理报文归因同
                                        // 前台——随父会话（`_subagent` 轮目录）。
                                        log_session_key: Some(bg_parent_session_key.clone()),
                                        cancel_token: Some(bg_cancel_token.clone()),
                                        registry_id: Some(bg_registry_id.clone()),
                                        // 所有权血统（堵洞①）：后台子代理同盖父 root。
                                        root_session_key: Some(parent_root.as_str()),
                                        ..Default::default()
                                    },
                                )
                                .await
                        }
                        None => {
                            // 注册表兜底：upgrade 失败时 run_detached 未调用，
                            // opts 的 registry_id 收尾不会发生——显式落 Failed
                            // 防 Running 幽灵（正常路径由 opts 自动收尾，两路
                            // 互斥不双写）。
                            nemesis_agent::subagent_registry::global().finish(
                                &bg_registry_id,
                                nemesis_agent::subagent_registry::SubagentStatus::Failed,
                                None,
                                None,
                                Some("agent loop is gone (gateway shutting down)".to_string()),
                            );
                            Err("agent loop is gone (gateway shutting down)".to_string())
                        }
                    };
                    // 件2：SubagentStop（观察型）——完成后、continuation 回灌
                    // bus 前。「cancelled」= 任务 spawn 后 loop 已亡（路径
                    // 唯一取消形态，upgrade 失败）；「failed」= 其余 Err。
                    if let Some(bridge) = &bg_bridge {
                        let outcome = match &result {
                            Ok(_) => "completed",
                            Err(e) if e.contains("agent loop is gone") => "cancelled",
                            Err(_) => "failed",
                        };
                        bridge
                            .dispatch_subagent_stop(
                                &bg_info,
                                outcome,
                                result.as_ref().err().map(String::as_str),
                            )
                            .await;
                    }
                    let (content, status, error) = match &result {
                        Ok(text) => (
                            // 模型别名坏降级：后台路径同附尾注记（回灌
                            // 内容与前台语义一致）。
                            format!("{text}{}", degrade_note),
                            "ok",
                            None,
                        ),
                        Err(e) => (
                            format!("[后台子代理任务失败] {}", e),
                            "error",
                            Some(e.clone()),
                        ),
                    };
                    // 续行回灌（Continuation class，msg_class 单轨
                    // 2026-11-21）：构造器烤死 channel="system" + class；
                    // sender 保持 `subagent_continuation:{task_id}` 前缀形态
                    // （闸顶续行臂按前缀提取 task_id 路由）。status/error/
                    // source 章随行（续行 tool 结果组装消费）。
                    // BUG-20261230-016 横向：发布接受度消费——拒绝不得谎报
                    // 「published」（诚实留痕纪律；快照仍在续行 store）。
                    let delivered = bus.publish_inbound(
                        nemesis_types::channel::InboundMessage::continuation(
                            format!(
                                "{}{}",
                                nemesis_types::constants::SUBAGENT_CONTINUATION_PREFIX,
                                bg_task_id
                            ),
                            // 子代理可见性：父会话键随行——项目会话派发的后台
                            // 任务完成回灌项目 loop（manager 按归属路由），不再全局
                            // 短路进主 loop（项目快照在项目 loop 的 continuation
                            // store，主 loop 加载必 miss）。
                            bg_parent_session_key,
                            content,
                        )
                        .with_metadata("status", status)
                        .with_metadata_opt("error", error)
                        .with_metadata("source", "background_subagent"),
                    );
                    if delivered {
                        tracing::info!(
                            task_id = %bg_task_id,
                            status,
                            "[SpawnTool] background sub-agent finished, completion published to bus"
                        );
                    } else {
                        tracing::warn!(
                            task_id = %bg_task_id,
                            status,
                            "[SpawnTool] background sub-agent finished, completion NOT delivered to bus (no receivers or bus closed); snapshot remains in continuation store"
                        );
                    }
                });
                Ok(format!("__BG_SPAWN__:{}", task_id))
            })
        },
    ));
}

/// 把子代理飞行中驾驶闭包注入 steer 共享槽（项3）。
///
/// 捕获 `Weak<AgentLoop>`（与 [`inject_spawn_fn`] 同款防环形态）——升级
/// 失败（loop 重建窗口）诚实报错，下一轮工厂重建会重新 set（OnceLock
/// 已满则静默忽略，工具仍指旧槽？不——槽原件每次 `build_shared_tool_config`
/// 新建，工具实例也随 loop 重建新建，同槽同批，无陈旧窗口）。
/// 校验链（estop/在册/非终态/loop_origin 比对）单一裁决点在
/// `AgentLoop::steer_subagent`，闭包只做转发。
pub(super) fn inject_steer_fn(
    loop_arc: &Arc<nemesis_agent::r#loop::AgentLoop>,
    steer_slot: &Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SubagentSteerFn>>,
) {
    let weak = Arc::downgrade(loop_arc);
    let _ = steer_slot.set(Arc::new(move |id: &str, instruction: &str| {
        let loop_arc = weak
            .upgrade()
            .ok_or_else(|| "agent loop is being rebuilt; retry shortly".to_string())?;
        loop_arc.steer_subagent(id, instruction)
    }));
}

/// 把剩余上下文读数闭包注入 `session_context_status` 工具共享槽（B77）。
///
/// 捕获 `Weak<AgentLoop>`（与 [`inject_steer_fn`] 同款防环形态）——升级
/// 失败（loop 重建窗口）回灌 JSON `error` 字段（工具回灌面是 JSON 文本，
/// 错误也在 JSON 内诚实标注，模型可据此稍后重试）。取数单一真相源 =
/// `AgentLoop::session_context_status`（WSAPI `chat.context_status` 同源）。
pub(super) fn inject_context_status_fn(
    loop_arc: &Arc<nemesis_agent::r#loop::AgentLoop>,
    context_status_slot: &Arc<std::sync::OnceLock<nemesis_agent::loop_tools::ContextStatusFn>>,
) {
    let weak = Arc::downgrade(loop_arc);
    let _ = context_status_slot.set(Arc::new(move |session_key: &str| match weak.upgrade() {
        Some(l) => l.session_context_status(session_key),
        None => serde_json::json!({
            "error": "agent loop is being rebuilt; retry shortly"
        }),
    }));
}

/// 图像模型解析（generate_image 注册闸的单一裁决点）。
///
/// `tools.image_gen.model` 别名优先（别名可命中 model_name 或 wire model
/// 名，且必须是 images-openai 条目——工具只说 images/generations wire）；
/// 未指定时取**唯一** images-openai 条目，多于一个 = 歧义诚实报错。
/// 返回 (api_base, api_key, wire model 名)。
pub(crate) fn resolve_image_model(
    config: &nemesis_config::Config,
) -> Result<(String, String, String), String> {
    let alias = config
        .tools
        .image_gen
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let entries: Vec<&nemesis_config::ModelConfig> = match alias {
        Some(a) => {
            let hits: Vec<_> = config
                .model_list
                .iter()
                .filter(|m| m.model_name == a || m.model == a)
                .collect();
            match hits.len() {
                0 => {
                    return Err(format!(
                        "tools.image_gen.model '{a}' 在 model_list 中不存在"
                    ));
                }
                1 => hits,
                n => {
                    return Err(format!(
                        "tools.image_gen.model '{a}' 命中 {n} 个条目，请在 model_list 去重"
                    ));
                }
            }
        }
        None => {
            let hits: Vec<_> = config
                .model_list
                .iter()
                .filter(|m| nemesis_types::capability::is_image_protocol(&m.protocol))
                .collect();
            match hits.len() {
                0 => {
                    return Err(
                        "未配置图像模型（model_list 无 images-openai 条目；先用 model add \
                         --protocol images-openai 添加，或以 tools.image_gen.model 指定别名）"
                            .to_string(),
                    );
                }
                1 => hits,
                n => {
                    return Err(format!(
                        "images-openai 条目有 {n} 个（歧义），请在 tools.image_gen.model 指定别名"
                    ));
                }
            }
        }
    };
    let m = entries[0];
    if !nemesis_types::capability::is_image_protocol(&m.protocol) {
        return Err(format!(
            "图像模型条目 '{}' 的 protocol 不是 images-openai（generate_image 只说 images/generations wire）",
            if m.model_name.is_empty() {
                &m.model
            } else {
                &m.model_name
            }
        ));
    }
    if m.api_base.trim().is_empty() {
        return Err(format!(
            "图像模型条目 '{}' 未配置 api_base",
            if m.model_name.is_empty() {
                &m.model
            } else {
                &m.model_name
            }
        ));
    }
    Ok((m.api_base.clone(), m.api_key.clone(), m.model.clone()))
}

/// 常驻路由的 agent 身份解析闭包（统一定义 = tasks.db agents 表
/// 经进程槽 manager 现读——loop 建成早于实体引导（首次 boot 时序：
/// build_agent_loop 先于 agents 桥），静态绑定必空，只能调用时解析）。
/// 谓词选中记录 → `(agent_id, exec_root)`（exec_root 来自记录——
/// project=项目目录 / selfbuilt=home，supervisor spawn 时写进子进程
/// env）；manager 未装 / 记录缺席 / 读库失败 = `None`（工具调用时
/// 诚实回落 per-call 路径）。main 不走本闭包（无实体，静态合成，
/// 见 agent_factory/main.rs）。
pub(super) fn persistent_resolve_by(
    pred: impl Fn(&nemesis_taskstore::AgentRecord) -> bool + Send + Sync + 'static,
) -> std::sync::Arc<dyn Fn() -> Option<(String, std::path::PathBuf)> + Send + Sync> {
    std::sync::Arc::new(move || {
        let mgr = crate::agents::manager()?;
        mgr.list()
            .ok()?
            .into_iter()
            .find(|rec| pred(rec))
            .map(|rec| {
                (
                    rec.agent_id.clone(),
                    std::path::PathBuf::from(&rec.exec_root),
                )
            })
    })
}

/// 第 4 步：档位路由执行器——常驻执行体的 per-agent 分派器。每次调用
/// **现读** agents 表记录的 `runtime_backend`（统一定义；`update_backend`
/// 落库后下一次调用即生效，无需重建 loop—— ⑦「上层无感切档」的实现锚）：
/// - `vm` → manager 的 VM 后端槽（未装配 = `Unavailable`，上层回落 per-call
///   并 info 留痕——与「开关关」同语义的诚实降级）；
/// - `process` / manager 未装 / 读库失败 → 进程档（保守默认，行为不变；
///   off-state 记录默认全 `process`，行为与字节一致）。
///
/// 进程监督器 Arc 在 loop 建成时捕获；VM 槽经 manager **每调用现取**——
/// VM supervisor 装配晚于 loop 构建（post_agent 晚注入纪律），静态绑定必空。
struct BackendRoutingExecutor {
    process: Arc<crate::agents::runtime::AgentRuntimeSupervisor>,
}

#[async_trait::async_trait]
impl nemesis_agent::remote_executor_tool::PersistentExecutor for BackendRoutingExecutor {
    async fn execute_persistent(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
        tool: &str,
        args: &str,
        context: &nemesis_agent::context::RequestContext,
    ) -> Result<String, nemesis_agent::remote_executor_tool::PersistentCallError> {
        use nemesis_agent::remote_executor_tool::PersistentCallError;

        let mgr = crate::agents::manager();
        let backend = mgr
            .as_ref()
            .and_then(|m| m.get(agent_id).ok().flatten())
            .map(|rec| rec.runtime_backend)
            .unwrap_or_default();
        if backend == nemesis_taskstore::agents::runtime_backend::VM {
            let vm = mgr
                .as_ref()
                .and_then(|m| m.vm_backend())
                .ok_or_else(|| {
                    // 档位为 vm 的 agent 不经宿主执行——host_fallback=false
                    // 禁回落（宿主与 guest 文件视图不同）。
                    PersistentCallError::Unavailable {
                        message: format!(
                            "agent {agent_id} 档位为 vm 但 VM 后端未装配（vm feature 关闭或 gateway 未装配）"
                        ),
                        host_fallback: false,
                    }
                })?;
            return vm
                .execute_persistent(agent_id, exec_root, tool, args, context)
                .await;
        }
        self.process
            .execute_persistent(agent_id, exec_root, tool, args, context)
            .await
    }
}

/// 常驻路由构造（supervisor 在场 + 解析闭包 → PersistentRoute）。
/// None = 无 supervisor 形态（headless run / acp / 测试），工厂跳过挂接。
/// 第 4 步起 executor 一律经档位路由执行器（per-agent `runtime_backend`
/// 现读分派 vm/process——VM 槽缺席时 VM 档记 Unavailable 回落 per-call，
/// 进程档行为与一致）。
pub(super) fn persistent_route_for(
    shared: &SharedResources,
    resolve: std::sync::Arc<dyn Fn() -> Option<(String, std::path::PathBuf)> + Send + Sync>,
) -> Option<nemesis_agent::PersistentRoute> {
    let process = shared.agent_runtime.as_ref()?;
    let executor: Arc<dyn nemesis_agent::remote_executor_tool::PersistentExecutor> =
        Arc::new(BackendRoutingExecutor {
            process: process.clone(),
        });
    Some(nemesis_agent::PersistentRoute { resolve, executor })
}

/// 行动代理 + 治理补全：connector 治理面装配——
/// `connector_find` / `connector_invoke` 注册 + 独占隐藏表供给器注入。
/// 主 loop（[`build_agent_loop`]）与统一工厂（[`build_agent_loop_from_spec`]：
/// 项目 loop / selfbuilt 记录 loop）共用，独占接管不再有项目会话旁路；
/// 集群 worker 维持不开行动面（v1 决策）。
///
/// **调用时机**：loop `Arc` 定型之后（`set_loop` 存 `Weak`、独占闭包回读
/// 快照都要 `Weak<Arc>`）；注册本身无条件（总闸可见性裁决全走运行期
/// 双闸：build_tool_defs 供给过滤 + dispatch 诚实拒绝，均 fresh-read
/// config）——注册无害，工具定义挂在注册表不等于供给给模型。注册期静态
/// 声明只给 connector_find（纯读编排面 → Internal LOW）；connector_invoke
/// **不静态声明**——per-op 风险经 `Tool::operation_override` 每次调用投影
/// （dispatch 嗅探写 metadata 三键，管线按 op_type 裁决），清单解析不出 =
/// 未知名 fail-closed CRITICAL 兜底。
///
/// 治理资产恒锚主 workspace（`shared.workspace_dir()`：连接器注册表 /
/// sidecar / 凭据 / 总闸 config.json）——项目 loop 的 exec_root 是项目目录，
/// 治理配置不随执行根走。
#[cfg(all(feature = "security", feature = "connectors"))]
pub(crate) fn register_connector_governance(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    shared: &Arc<SharedResources>,
) {
    nemesis_security::types::declare_tool_operation(
        crate::flow::connector_tools::FIND_TOOL_NAME,
        nemesis_security::types::OperationType::Internal,
    );
    let connector_ws = shared.workspace_dir();
    let find_tool = Arc::new(crate::flow::connector_tools::ConnectorFindTool::new(
        connector_ws.clone(),
    ));
    agent_loop.register_plugin_tool(
        crate::flow::connector_tools::FIND_TOOL_NAME.to_string(),
        find_tool.clone(),
    );
    let invoke_tool = Arc::new(crate::flow::connector_tools::ConnectorInvokeTool::new(
        connector_ws.clone(),
        shared.home.join("config.json"),
        shared.security_plugin.clone(),
    ));
    agent_loop.register_plugin_tool(
        crate::flow::connector_tools::INVOKE_TOOL_NAME.to_string(),
        invoke_tool.clone(),
    );
    // 两个 connector 工具都要 loop 快照——invoke 解析镜像 op
    // （args_schema + 镜像成员判定），find 枚举镜像面（connector_find
    // 输出的 mirrors 数组）。
    find_tool.set_loop(Arc::downgrade(agent_loop));
    invoke_tool.set_loop(Arc::downgrade(agent_loop));
    // （收官批）：远程执行面——集群 RPC 通道在场时注入 remote_call_fn
    // （与 cluster_rpc 工具同源闭包；cluster 关闭 = None = target_node
    // 诚实报错）。凭据不跨节点：payload 无凭据，对端用自己的 vault。
    if let Some(ref call_fn) = shared.cluster_rpc_call_fn {
        invoke_tool.set_remote_call_fn(call_fn.clone());
    }
    // （独占接管）：独占隐藏表供给器——闭包每次现扫
    // （注册表 + sidecar + MCP 工具快照，磁盘真相），算出的完整工具名
    // 清单由 AgentLoop 并入供给过滤与 dispatch 出处感知闸（见
    // tool_defs/tool_dispatch）。
    let exclusive_loop = Arc::downgrade(agent_loop);
    agent_loop.set_exclusive_hidden_provider(Arc::new(move || {
        let Some(loop_arc) = exclusive_loop.upgrade() else {
            return Vec::new();
        };
        let names: Vec<String> = loop_arc
            .mcp_tool_snapshot()
            .read()
            .iter()
            .map(|e| e.name.clone())
            .collect();
        nemesis_connectors::registry::exclusive_hidden_tools(&connector_ws, &names)
    }));
    info!("[AgentFactory] connector governance registered (find + invoke + exclusive provider)");
}

/// 会话钩子自管面：`hooks` 工具（HOOK 会话圈定批次三）——单工具多
/// action（add/delete/list），sid 取 `context.session_key`（结构上只能给
/// 自己设），写 `hooks.json` 的 scope 圈定工具专属组（统一存储 RMW API
/// 原子落盘）。落盘即热更（2026-11-20 即刻生效语义：桥恒在，见
/// `cc_hooks::load_from_dir`）。add/delete 静态 FileWrite
/// （HIGH → 审批卡）；list 投影 internal 只读直通。仅主 gateway loop /
/// 项目 loop 调用（集群走 `register_tools_and_mcp` 公共路径天然排除；
/// run/acp headless 不装）。
pub(crate) fn register_hooks_tool(
    agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>,
    shared: &Arc<SharedResources>,
) {
    #[cfg(feature = "security")]
    nemesis_security::types::declare_tool_operation(
        crate::hooks_tool::TOOL_NAME,
        nemesis_security::types::OperationType::FileWrite,
    );
    let config_dir = nemesis_path::workspace_config_dir(&shared.workspace_dir());
    agent_loop.register_plugin_tool(
        crate::hooks_tool::TOOL_NAME.to_string(),
        Arc::new(crate::hooks_tool::HooksTool::new(config_dir)),
    );
    info!("[AgentFactory] hooks tool registered (session-scoped hooks self-management)");
}

/// Register all tools and enable MCP on the given AgentLoop.
///
/// Shared between main agent and cluster agent. The caller is responsible for
/// registering cluster_rpc with call_fn after this call.
/// VM 档执行环境注记（审计收口）：vm 档 agent 每轮 build_messages 注入
/// guest 路径语义——治「模型拿宿主 Windows 绝对路径打 VM 文件工具吃
/// ENOENT」的迷惑（真机实测：list_dir C:\… → guest ENOENT）。常量文本
/// 跨轮字节稳定，prompt cache 前缀不受损。
const EXEC_ENV_VM_NOTE: &str = "exec_env: 文件/exec 工具当前经 VM guest（Linux）执行，工作区根 = /workspace（POSIX 路径形态）；不要使用宿主 Windows 绝对路径（C:\\…）";

pub(super) fn register_tools_and_mcp(
    agent_loop: &mut nemesis_agent::r#loop::AgentLoop,
    shared: &Arc<SharedResources>,
    tool_config: &nemesis_agent::SharedToolConfig,
    executor_channel: Option<&Arc<nemesis_agent::ExecutorChannel>>,
    persistent: Option<&nemesis_agent::PersistentRoute>,
) {
    let mut all_tools = nemesis_agent::register_shared_tools(tool_config);

    // Executor separation (Layer 1): replace the MOVE tool set with
    // RemoteExecutorTool bridges that proxy execute() to a child process.
    // Metadata (description / parameters / preview) delegates to the local
    // impl, so the LLM sees byte-identical schemas and the checkpoint safety
    // net still snapshots file writes.
    //
    // 常驻路由在场时每个桥挂 persistent 询问（身份解析成功 → 常驻
    // 执行体；Unavailable → 本通道 per-call 回落；ToolFailed → 原样上抛）。
    if let Some(channel) = executor_channel {
        for name in nemesis_agent::MOVE_TOOLS {
            if let Some(local) = all_tools.remove(*name) {
                let mut bridge = nemesis_agent::RemoteExecutorTool::new(
                    (*name).to_string(),
                    local,
                    channel.clone(),
                );
                if let Some(route) = persistent {
                    bridge = bridge.with_persistent(route.clone());
                }
                all_tools.insert((*name).to_string(), Box::new(bridge));
            }
        }
        // VM 档执行环境注记（审计收口）：桥真正挂上才安装 resolver——
        // 每轮 build_messages 现查档位（与 BackendRoutingExecutor 同源
        // resolve 闭包），vm 档注入 guest 路径语义行，process 档空串字节
        // 不变。安装闸放在桥挂载成功分支内：executor.enabled=false 的死
        // 配置形态工具根本不路由 VM，注入「文件走 VM」会是主动撒谎（该
        // 形态由下方 else 臂 warn 负责）。
        if let Some(route) = persistent {
            let resolve = route.resolve.clone();
            agent_loop.set_exec_env_resolver(std::sync::Arc::new(move || {
                let Some((agent_id, _)) = resolve() else {
                    return String::new();
                };
                crate::agents::manager()
                    .as_ref()
                    .and_then(|m| m.get(&agent_id).ok().flatten())
                    .filter(|rec| {
                        rec.runtime_backend == nemesis_taskstore::agents::runtime_backend::VM
                    })
                    .map(|_| EXEC_ENV_VM_NOTE.to_string())
                    .unwrap_or_default()
            }));
        }
    } else {
        // 死配置闸（审计发现的诚实缺口告警半边）：executor.enabled=false
        // 时上面的桥挂载整段跳过，BackendRoutingExecutor 无消费点——agents
        // 表任何 vm 档记录在此形态下 runtime_backend=vm 静默无效（工具全在
        // 宿主执行）。装配期是同时知道「桥没挂」与「有 vm 档」两个事实的
        // 唯一低成本检测点，每次 loop 重建都会过（覆盖启动/重启/改配后的
        // 下一次重建）。
        let vm_agents: Vec<String> = crate::agents::manager()
            .as_ref()
            .and_then(|m| m.list().ok())
            .map(|recs| {
                recs.iter()
                    .filter(|r| r.runtime_backend == nemesis_taskstore::agents::runtime_backend::VM)
                    .map(|r| r.agent_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        if !vm_agents.is_empty() {
            tracing::warn!(
                agents = ?vm_agents,
                "[AgentFactory] executor 分离未启用（config.json executor.enabled=false），但 agents 表存在 vm 档记录：runtime_backend=vm 静默无效，文件/exec 工具仍在宿主执行。启用 VM 后端需置 executor.enabled=true 并重启"
            );
        }
    }

    // browser 工具（VM 档 guest 内 headless chromium + CDP，guest
    // 执行体 = nemesis-guest src/browser.rs）。注册闸 = persistent 路由
    // 在场（gateway 形态；headless run/acp 无 agents 表解析面，注册了也
    // 永远解析失败——诚实缺省，generate_image 同款注册闸风格）。执行时
    // 现查 agents 表档位，非 VM 档诚实报错（进程档没有浏览器执行体，
    // 不回落宿主——与 ToolFailed「绝不回落」语义同源）。
    if let Some(route) = persistent {
        all_tools.insert(
            crate::vm::browser_tool::TOOL_NAME.to_string(),
            Box::new(crate::vm::browser_tool::VmBrowserTool::new(
                route.resolve.clone(),
            )),
        );
    }

    let tool_count = all_tools.len();
    for (name, tool) in all_tools {
        agent_loop.register_tool(name, tool);
    }

    // 集群专业职能框架：generate_image 工具（三 loop 统一注册面：主/
    // 项目/集群）。注册闸 = 图像模型可解析——未配置/歧义/缺 api_base =
    // 不注册 + info 诚实缺省（图像是可选能力，不炸装配）；解析失败的
    // 具体原因打在日志里，模型管理页可照单补配。
    {
        let cfg_handle = shared.config_store.handle();
        let cfg_guard = cfg_handle.read();
        match resolve_image_model(&cfg_guard) {
            Ok((api_base, api_key, model)) => {
                let timeout = cfg_guard.tools.image_gen.effective_timeout_secs();
                // 会话资产区（2026-11-12）双根：homes_root = 主 workspace
                // （2026-11-16 污染修复：会话资产区树统一锚主 workspace，
                // 恒定不随 loop workspace_root 走——项目 loop 经统一注册
                // 面同样接 generate_image，产物也不落项目目录）；fallback_root = 主
                // workspace（未绑定存量会话产物落全局 images/，行为零变化）。
                let homes_root = shared.workspace_dir().to_path_buf();
                let fallback_root = shared.workspace_dir().to_path_buf();
                agent_loop.register_tool(
                    crate::image_gen_tool::TOOL_NAME.to_string(),
                    Box::new(crate::image_gen_tool::GenerateImageTool::new(
                        api_base,
                        api_key,
                        model.clone(),
                        timeout,
                        homes_root,
                        fallback_root,
                    )),
                );
                info!("[AgentFactory] generate_image tool registered (model={model})");
            }
            Err(e) => {
                info!("[AgentFactory] generate_image 未注册: {e}");
            }
        }
    }

    // 浏览器接管框架（2026-11-15）：host_browser 工具（三 loop 统一注册
    // 面，generate_image 同位置）。注册闸 = browser feature ×
    // BrowserManager 在场（gateway 装配期 Some；headless/测试 None = 诚实
    // 缺省，不注册）。静态声明兜底 = NetworkRequest（navigate 是工具内
    // 最高档动作——畸形 args 未知名 fail-closed 前的合理档位；正常 per-op
    // 风险走 Tool::operation_override 每次调用投影）。
    #[cfg(feature = "browser")]
    if let Some(manager) = shared.browser_manager.clone() {
        #[cfg(feature = "security")]
        nemesis_security::types::declare_tool_operation(
            crate::host_browser_tool::TOOL_NAME,
            nemesis_security::types::OperationType::NetworkRequest,
        );
        agent_loop.register_tool(
            crate::host_browser_tool::TOOL_NAME.to_string(),
            Box::new(crate::host_browser_tool::HostBrowserTool::new(
                manager,
                shared.workspace_dir().to_path_buf(),
                shared.estop.clone(),
                #[cfg(feature = "security")]
                shared.security_plugin.clone(),
                #[cfg(not(feature = "security"))]
                None,
            )),
        );
        info!("[AgentFactory] host_browser tool registered");
    }

    if shared.mcp_enabled {
        // （BUG-20261217-035）MCP 回图 sink 根显式传主 workspace（bot 域
        // 产物根）——项目 loop 边界根是用户项目目录，回图落进去 = 污染
        // 真实工作树且 temp/ 无清扫覆盖。主/自建/集群 worker loop 边界根
        // 与 workspace_dir 同值，行为零变化；ACP 形态走 bot 资产根
        // （BUG-20261226-027——其 workspace 是编辑器 cwd，回图 temp 不得
        // 落用户项目树）；与上方 bot_artifacts_root / todo.workspace 同一
        // 批「数据归属主 workspace」裁决。
        // （B68/B63）问题面在场的 loop 才把 question 槽透传给 manager 装
        // elicitation 宿主回调（MCP server→client 实时问询与任务
        // input_required 落 Dashboard 问题卡；与 question 工具同一槽）。
        // 任务日志根随产物根走（`<root>/logs/mcp_tasks`），问题面无关——
        // 句柄持久化对所有 loop 形态一致。
        let question_slot = if shared.has_question_surface() {
            Some(shared.question_slot.clone())
        } else {
            None
        };
        agent_loop.enable_mcp_reload_with_question_slot(
            shared.mcp_config_path.clone(),
            Some(shared.asset_workspace_dir()),
            question_slot,
        );
    }

    info!(
        "[AgentFactory] Tools registered: {}{}",
        tool_count,
        if shared.mcp_enabled { " + MCP" } else { "" }
    );
}

// ---------------------------------------------------------------------------
// build_cluster_agent_loop — cluster agent factory
// ---------------------------------------------------------------------------
/// tool_policy JSON →（hidden 折算表, allow 白名单）。deny ∪ hidden
/// 原样合并（通配语义由消费方 `tool_name_matches_hidden` 承担）；allow
/// 原样透传（白名单折叠需注册面，build 侧算）。非字符串条目忽略、
/// 空串剔除；非对象 / 缺键 = 空（无策略语义）。
pub(crate) fn tool_policy_fold(policy: &serde_json::Value) -> (Vec<String>, Vec<String>) {
    let pull = |key: &str| -> Vec<String> {
        policy
            .get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| e.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<String>>()
            })
            .unwrap_or_default()
    };
    let mut hidden = pull("hidden");
    for name in pull("deny") {
        if !hidden.contains(&name) {
            hidden.push(name);
        }
    }
    (hidden, pull("allow"))
}

/// persona_refs JSON → 人格目录。`{"dir": "<abs path>"}` = Some；
/// Null / 缺 dir / 空串 = None（ContextBuilder 锚 exec_root）。路径不在此
/// 校验存在性——build 侧目录缺席时 ContextBuilder 自然回落空身份（与
/// 项目目录无 IDENTITY 同态），注册时不因软引用缺席拒绝创建。
pub(crate) fn persona_dir_from_refs(refs: &serde_json::Value) -> Option<std::path::PathBuf> {
    refs.get("dir")
        .and_then(|d| d.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
}

/// 记忆分域 layout 统一定义：namespace → 增强内存 data_dir。
/// 自建 agent 独占域 = `workspace/memory/<namespace>/memory_vector`
/// （episodic jsonl / 向量库 / graph 全部落域内，主 corpus 不可）。
#[cfg(feature = "memory")]
fn namespaced_memory_data_dir(workspace: &std::path::Path, namespace: &str) -> std::path::PathBuf {
    workspace
        .join("memory")
        .join(namespace)
        .join("memory_vector")
}

/// 记忆分域选域决策统一定义。空 namespace（main/项目镜像）= None
/// （剥离，增强内存是主 workspace 资产，行为零变化）；非空且增强内存
/// 总开关开 = 本域 manager；总开关关 = None（全域一致关闭，自建域不旁路）。
#[cfg(feature = "memory")]
pub(super) fn memory_manager_for_namespace(
    shared: &SharedResources,
    namespace: &str,
) -> Option<Arc<nemesis_memory::manager::MemoryManager>> {
    if namespace.is_empty() {
        return None;
    }
    memory_manager_for_data_dir(
        shared,
        &namespaced_memory_data_dir(&shared.workspace_dir(), namespace),
    )
}

/// （项目 home 收编）：显式 data_dir 选域（namespace 链路的
/// 姊妹函数——namespace 的唯一历史用途就是拼 data_dir，项目形态 data_dir
/// 落 agent home，不经 workspace 拼路径）。总开关关 = None（全域一致关闭，
/// 项目域不旁路）；目录由调用方（build 侧物化）保证在场。
///
/// v3 批次 4 三闸（域 manager 装配单点，全部域形态消费方同源生效——
/// fork 域 / 项目固定臂 / 自建 namespace 域 / worker 域 / 注入解析臂）：
/// - **⑤ 前置闸**：主 manager 缺席或主域向量未启用（插件缺席/被释放）=
///   域构造诚实拒绝（None → 调用方回落固定臂/主域）——不构造一个注定
///   init 失败的域实例（绕开 plugin PERMANENTLY_FREED 边缘约束，也杜绝
///   ③ 的插件缺席写全局配置路径在本函数触发）；
/// - **③ 域形态构造**：`with_config_dir_for_domain`——init 失败只降级本
///   域（fail-closed），绝不写共享 config.enhanced_memory.json 翻转全局
///   开关、绝不回落主池（回落 = 会话记忆泄进全局池，违反分离制）；
/// - **② recall gate 随域挂**：每域 manager 构造时同源装配质量闸（与
///   主 manager 装配点同构造；gate 是 manager 实例字段，注入/工具两路
///   都过同一闸）。
#[cfg(feature = "memory")]
pub(super) fn memory_manager_for_data_dir(
    shared: &SharedResources,
    data_dir: &std::path::Path,
) -> Option<Arc<nemesis_memory::manager::MemoryManager>> {
    let main_mgr = shared.memory_manager.as_ref()?;
    if !main_mgr.is_vector_enabled() {
        return None;
    }
    let mgr = Arc::new(
        nemesis_memory::manager::MemoryManager::with_config_dir_for_domain(
            data_dir,
            &shared.workspace_dir().join("config"),
        ),
    );
    // 记忆投毒隔离：命名空间/项目域与主 workspace 同源双信号内容闸
    //（项目域不旁路）。
    #[cfg(feature = "security")]
    crate::memory::memory_content_gate::install_content_gate(&mgr, &shared.workspace_dir());
    // ② recall gate 随域挂（config 快照即取即放，guard 不跨 await）。
    let cfg_snapshot = shared.config_store.handle().read().clone();
    if let Some(gate) = crate::memory::recall_gate::build_recall_gate(&cfg_snapshot) {
        mgr.set_recall_gate(gate);
    }
    Some(mgr)
}

/// v3 批次 4（①）：注入通道会话域解析器装配单一入口（主 loop 与
/// spec/项目 loop 同源）。三合一：解析真相源
/// [`nemesis_agent::session_home::resolve_session_memory_domain`]、
/// 域构造单点 [`memory_manager_for_data_dir`]、闭包局部缓存。返回
/// `session_key → Option<Arc<MemoryManager>>`：`Some` = fork / 新建项目
/// （home_type=project）/ 新建 cluster worker（home_type=cluster）会话的
/// 私有池 manager；`None` = 回落调用方的固定臂（主 loop=主域全局池、
/// spec loop=项目镜像域/自建域，普通会话行为零变化）。缓存只收 `Some`
/// （`None` 每轮重解析——前置闸早退是廉价路径，会话 home 惰性绑定后能
/// 及时跟上）；缓存随闭包生灭（loop 重建 = 重新读配置语义保持）。
#[cfg(feature = "memory")]
pub(super) fn build_inject_domain_resolver(
    shared: &Arc<SharedResources>,
) -> Arc<dyn Fn(&str) -> Option<Arc<nemesis_memory::manager::MemoryManager>> + Send + Sync> {
    let homes_root = shared.workspace_dir().to_path_buf();
    let shared_for_domains = shared.clone();
    let cache: Arc<
        parking_lot::Mutex<
            std::collections::HashMap<String, Option<Arc<nemesis_memory::manager::MemoryManager>>>,
        >,
    > = Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new()));
    Arc::new(move |session_key: &str| {
        let dir =
            nemesis_agent::session_home::resolve_session_memory_domain(&homes_root, session_key)?;
        {
            let guard = cache.lock();
            if let Some(m) = guard.get(session_key) {
                return m.clone();
            }
        }
        let built = memory_manager_for_data_dir(&shared_for_domains, &dir);
        if built.is_some() {
            cache.lock().insert(session_key.to_string(), built.clone());
        }
        built
    })
}
/// 距下一个本地午夜的秒数（naive 墙钟差，不做时区查找）。
///
/// 旧实现 `Local.from_local_datetime(..).unwrap()` 在「本地午夜不存在」的
/// 时区（春令时跳变恰好落在 00:00——古巴/智利等真实存在）拿到
/// `LocalResult::None` → unwrap panic → 清扫 task 死亡，SessionStore /
/// rpc_cache / spill 三条 TTL 循环进程内永久停摆。naive 墙钟差天然免疫：
/// 跳变夜墙钟差比真实时长短 1h，睡完恰好落在跳变后第一个有效时刻
/// （01:00）；回拨夜会早醒一次（幂等清理，无害）。
///
/// `pub(crate)`：`cluster_service::spawn_results_midnight_sweeper`
/// （rpc_cache/results 运行期午夜清扫，BUG-20261129-025）同源消费。
pub(crate) fn secs_until_next_local_midnight<Tz: chrono::TimeZone>(
    now: chrono::DateTime<Tz>,
) -> u64 {
    let tomorrow_midnight = now
        .date_naive()
        .succ_opt()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .unwrap_or_else(|| now.date_naive().and_hms_opt(23, 59, 59).unwrap());
    tomorrow_midnight
        .signed_duration_since(now.naive_local())
        .num_seconds()
        .max(60) as u64
}

/// Per-label once-guard registry（BUG-20261122-033）：`build_*_agent_loop`
/// 在 agent 重建（persona 激活/恢复/删除-active 的 restart_agent stop→start
/// 链、集群人格切换）时会再跑——不设闸的话每次重建都叠加一个 immortal 午夜
/// 清理任务，并钉住一份建时快照的陈旧 SessionStore（内存会话 map 不随重建
/// 释放，长驻 gateway 随切换次数线性增长）。与
/// [`spawn_rpc_cache_cleanup`] / [`spawn_daily_spill_cleanup`] 的进程级
/// OnceGuard 同族纪律；本 sweep 有 Main/Cluster 两个调用方，闸按 label
/// 分桶——两条构建线互不吞并（Cluster 首建不因 Main 先行而丢清扫）。
static DAILY_CLEANUP_SPAWNED_LABELS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<&'static str>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Spawn a background task that runs `cleanup_old_sessions(7)` every day at local midnight.
///
/// The task sleeps until the next local midnight, runs cleanup, then loops.
/// If the tokio runtime shuts down (gateway stop), the task is cancelled and
/// no further cleanups run — startup cleanup in `build_*_agent_loop` covers
/// the next start.
///
/// `label` 兼任 once-guard 分桶键（"Main" / "Cluster"）：同 label 重复调用
/// （agent 重建再入工厂）直接跳过并返回 `false`。午夜清扫是磁盘驱动
/// （`cleanup_old_sessions_detailed` 走 read_dir + remove_file，删除一次
/// 性——并发实例不会双触发 SessionEnd），首个实例足以覆盖；重复实例只会
/// 白扫目录 + 钉死陈旧 store 快照。返回 `true` = 本调用负责 spawn。
pub(super) fn spawn_daily_cleanup(
    store: Arc<nemesis_agent::session::SessionStore>,
    label: &'static str,
    cc_bridge: Option<std::sync::Arc<nemesis_agent::cc_hooks::CcHookBridge>>,
) -> bool {
    {
        let mut spawned = DAILY_CLEANUP_SPAWNED_LABELS.lock().unwrap();
        if !spawned.insert(label) {
            return false;
        }
    }
    let label = label.to_string();
    tokio::spawn(async move {
        loop {
            let sleep_secs = secs_until_next_local_midnight(chrono::Local::now());

            // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
            // re-park timer（家族纪律见 shutdown.rs 模块文档）。
            if !terminal_loop_tick(
                terminal_cancel_token(),
                tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)),
            )
            .await
            {
                break;
            }

            // detailed 版返回被删 key，逐个触发方言 SessionEnd
            // （观察型；无桥/cluster 侧 = 只清理不触发）。
            let removed = store.cleanup_old_sessions_detailed(7);
            let deleted = removed.len();
            if deleted > 0 {
                info!(
                    deleted,
                    label = %label,
                    "[AgentFactory] {} SessionStore daily midnight cleanup (TTL=7d)",
                    label
                );
                if let Some(bridge) = &cc_bridge {
                    let bridge = std::sync::Arc::clone(bridge);
                    let keys = removed.clone();
                    tokio::spawn(async move {
                        for key in &keys {
                            // BUG-20261212-042：SessionEnd 桥按归属取（项目/
                            // agents loop 各有自己的 CcHookBridge）；未装配/
                            // 未命中回落主桥。
                            let b = nemesis_web::handlers::projects::owned_session_cc_bridge(key)
                                .unwrap_or_else(|| std::sync::Arc::clone(&bridge));
                            b.on_session_end(key, "expired").await;
                        }
                    });
                }
            }
        }
    });
    true
}

/// rpc_cache continuation-snapshot TTL sweep (mirrors `spawn_daily_cleanup`).
///
/// `ContinuationManager::cleanup_old_snapshots(7d)` had no
/// production caller — snapshots whose callback never arrives accumulated
/// in `{workspace}/cluster/rpc_cache/` forever (and would be re-recovered
/// into memory by `recover_to_manager` after every restart). This runs a
/// sweep immediately at startup, then daily at local midnight, same as the
/// SessionStore TTL. Once-guard: `build_agent_loop` runs again on agent
/// rebuilds — only the first spawn survives for the process lifetime.
pub(super) fn spawn_rpc_cache_cleanup(mgr: Arc<nemesis_agent::ContinuationManager>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RPC_CACHE_CLEANUP_SPAWNED: AtomicBool = AtomicBool::new(false);
    if RPC_CACHE_CLEANUP_SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    const TTL: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);
    tokio::spawn(async move {
        // Startup sweep.
        let removed = mgr.cleanup_old_snapshots(TTL).await;
        if removed > 0 {
            info!(
                removed,
                "[AgentFactory] rpc_cache continuation startup cleanup (TTL=7d)"
            );
        }
        loop {
            let sleep_secs = secs_until_next_local_midnight(chrono::Local::now());

            // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
            // re-park timer（家族纪律见 shutdown.rs 模块文档）。
            if !terminal_loop_tick(
                terminal_cancel_token(),
                tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)),
            )
            .await
            {
                break;
            }

            let removed = mgr.cleanup_old_snapshots(TTL).await;
            if removed > 0 {
                info!(
                    removed,
                    "[AgentFactory] rpc_cache continuation midnight cleanup (TTL=7d)"
                );
            }
        }
    });
}

/// 每日午夜 spill retention 现读（BUG-20261128-019：删除面 fail-closed）。
///
/// config **读失败**（并发改写窗口 / 坏 JSON / 权限抖动）= `None` 跳过
/// 今夜，下夜重读——与 `logs_sweeper::read_logs_ttl`（BUG-20261127-034
/// 同一裁决）语义分层一致：读失败意味着用户策略**存在但此刻不可读**，
/// 按「猜的策略」（默认 7 天）删除会把用户显式设置的长保留
/// （如 `spill_retention_days: 3650`）降维成一晚清空——fail-open 方向；
/// 跳一夜只是延迟 24h，代价不对称。缺文件走 `load_config` 的 Ok 默认
/// Config 分支（用户无覆盖 = 默认语义，非读失败）。`Some(0)` = 用户关。
///
/// 返回：`None` = 本夜跳过；`Some(0)` = 永不清扫；`Some(n)` = 保留 n 天。
pub(super) fn read_spill_retention(config_path: &std::path::Path) -> Option<u64> {
    match nemesis_config::load_config(config_path) {
        Ok(c) => Some(c.agents.defaults.spill_retention_days.max(0) as u64),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "[AgentFactory] spill retention config read failed — skip tonight's sweep (retry tomorrow)"
            );
            None
        }
    }
}

/// daily-midnight spill retention sweep (mirrors `spawn_daily_cleanup`).
///
/// Retention days are re-read from config.json on EVERY run, so a dashboard
/// edit of `agents.spill_retention_days` applies at the next midnight without
/// a restart; `0` skips that night's sweep; a config **read failure** skips
/// that night too (BUG-20261128-019 fail-closed — see [`read_spill_retention`]).
/// Once-guard: `build_agent_loop` runs again on agent rebuilds (persona
/// activate etc.) — only the first spawn survives for the process lifetime
/// (one home per process).
pub(super) fn spawn_daily_spill_cleanup(
    spill_root: std::path::PathBuf,
    workspace: std::path::PathBuf,
    config_path: std::path::PathBuf,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SPILL_CLEANUP_SPAWNED: AtomicBool = AtomicBool::new(false);
    if SPILL_CLEANUP_SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        loop {
            let sleep_secs = secs_until_next_local_midnight(chrono::Local::now());

            // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
            // re-park timer（家族纪律见 shutdown.rs 模块文档）。
            if !terminal_loop_tick(
                terminal_cancel_token(),
                tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)),
            )
            .await
            {
                break;
            }

            // 每晚现读（热生效语义）；读失败 = 跳过今夜（BUG-20261128-019
            // fail-closed，见 `read_spill_retention` 文档），0 = 用户关。
            let Some(retention) = read_spill_retention(&config_path) else {
                continue;
            };
            if retention == 0 {
                continue;
            }
            // BUG-20261207-001：清扫段 spawn_blocking offload——
            // cleanup_expired 内含韧性删除 thread::sleep 退避，tokio::spawn
            // 任务直跑会阻塞 worker。
            // BUG-20261213-041：cleanup_expired_all——清扫面跟写入位
            // （会话 home 树 `home/spill/` 同扫，写入侧 2026-12-01 批次 2）。
            let (spill_root, workspace) = (spill_root.clone(), workspace.clone());
            let deleted = match tokio::task::spawn_blocking(move || {
                nemesis_agent::spill::cleanup_expired_all(&workspace, &spill_root, retention)
            })
            .await
            {
                Ok(deleted) => deleted,
                Err(e) => {
                    warn!(error = %e, "[AgentFactory] spill cleanup task join failed");
                    0
                }
            };
            if deleted > 0 {
                info!(
                    deleted,
                    retention_days = retention,
                    "[AgentFactory] spill daily midnight cleanup (TTL={}d)",
                    retention
                );
            }
        }
    });
}

/// (.4): semantic-embedder assembly helper. The providers Router is a
/// complete-but-not-yet-wired module (no production consumer builds it
/// today); this helper is the ready-made bridge for when it enters the
/// factory chain: it wires the memory manager's embedding backend (ONNX
/// plugin when loaded, n-gram fallback otherwise) into the router as the
/// SemanticEmbedder. Compilation-verified; invoked at Router adoption time.
#[allow(dead_code)]
#[cfg(feature = "memory")]
pub fn attach_semantic_embedder(
    router: &nemesis_providers::router::Router,
    memory: Option<&std::sync::Arc<nemesis_memory::manager::MemoryManager>>,
) {
    let Some(memory) = memory else {
        return; // no memory subsystem => Semantic degrades to fallback
    };
    let mgr = memory.clone();
    router.set_semantic_embedder(std::sync::Arc::new(move |text: &str| mgr.embed_text(text)));
}

/// BUG-20261215-001 决策纯函数：headless/ACP 记忆面装配判定（单一真相源，
/// run.rs / acp.rs 与测试三方同源）。enabled 且 plugin_onnx 闸 `Allow`
/// 才装配；其余四态（未启用 / 开关关 / 签名拦 / 缺省态）= None（诚实
/// 缺席 = registry 条件注册的模板预期形态，绝不静默降级）。
#[cfg(feature = "memory")]
pub(super) fn memory_assembly_decision(
    memory_enabled: bool,
    gate: &crate::plugins::native_plugins::GateOutcome,
) -> bool {
    memory_enabled
        && matches!(
            gate,
            crate::plugins::native_plugins::GateOutcome::Allow { .. }
        )
}

/// BUG-20261215-001：headless（run）/ACP 记忆面与 gateway 同源接线。
/// 此前两入口的 `SharedResources` 字面量漏 `memory_manager`（恒 None）——
/// config 开了强化记忆也只有 gateway 有记忆工具，headless/ACP 成为配置
/// 意图旁路（同文件的 estop/experts 注释明确「headless 不是旁路」纪律，
/// memory 是唯一漏网）。本函数 1:1 复刻 gateway ctx.rs 装配块：
/// memory.enabled && plugin_onnx 闸 Allow → `with_config_dir` 构造
/// （spawn_blocking 承载首次启用的同步模型下载）+ 双信号内容闸；
/// 其余 = Ok(None) 诚实缺席。
///
/// 已知边界（诚实声明）：首次启用且模型文件缺失时下载在任务内同步发生
/// （与 gateway 启动期同行为，单文件帽 600s/2GB）；gate 未放行的环境
/// （无 DLL / 未签名锚）恒 None，与 gateway 现状逐字节一致。
#[cfg(feature = "memory")]
pub(crate) async fn maybe_memory_manager(
    home: &std::path::Path,
    cfg: &nemesis_config::Config,
) -> anyhow::Result<Option<std::sync::Arc<nemesis_memory::manager::MemoryManager>>> {
    let memory_enabled = cfg.memory.as_ref().map(|m| m.enabled).unwrap_or(false);
    let workspace_dir = crate::common::workspace_path(home);
    let gate = crate::plugins::native_plugins::gate_load(
        &nemesis_path::workspace_config_dir(&workspace_dir),
        nemesis_config::plugins_native::NativePluginId::PluginOnnx,
    );
    if !memory_assembly_decision(memory_enabled, &gate) {
        tracing::info!(
            "[AgentFactory] headless/ACP 强化记忆不装配（memory.enabled={memory_enabled}, \
             plugin_onnx 闸={gate:?}）"
        );
        return Ok(None);
    }
    let memory_data_dir = workspace_dir.join("memory_vector");
    let config_dir = workspace_dir.join("config");
    let mgr = tokio::task::spawn_blocking({
        let memory_data_dir = memory_data_dir.clone();
        let config_dir = config_dir.clone();
        move || {
            nemesis_memory::manager::MemoryManager::with_config_dir(&memory_data_dir, &config_dir)
        }
    })
    .await
    .map_err(|e| anyhow::anyhow!("memory manager init panicked: {e}"))?;
    let mgr = std::sync::Arc::new(mgr);
    // #47 记忆投毒隔离：写入前双信号扫描（与 gateway 同款，W2 批三）。
    #[cfg(feature = "security")]
    crate::memory::memory_content_gate::install_content_gate(&mgr, &workspace_dir);
    tracing::info!(
        "[AgentFactory] headless/ACP Memory manager created (data_dir={})",
        memory_data_dir.display()
    );
    Ok(Some(mgr))
}

/// 非 memory 编译态：诚实缺席（工具注册侧同款 cfg 门；字段类型与
/// SharedResources.memory_manager 的 `Option<()>` 非 memory 形态对齐）。
#[cfg(not(feature = "memory"))]
pub(crate) async fn maybe_memory_manager(
    _home: &std::path::Path,
    _cfg: &nemesis_config::Config,
) -> anyhow::Result<Option<()>> {
    Ok(None)
}

/// BUG-20261216-022：headless（run）/ACP/mcp-serve skills 面与 gateway 同源
/// 接线。此前三入口的 `SharedResources` 字面量漏 `skills_loader`/`
/// skills_registry`（恒 None）——`skills_list`/`skills_info`（loader 门控）与
/// `find_skills`/`install_skill`（registry 门控）四个工具在非 gateway 入口
/// 全部缺席（headless 实测 skills_list = "Unknown tool"），成为「headless
/// 不是旁路」纪律的漏网面（同族先例 BUG-20261215-001 记忆面）。本函数 1:1
/// 复刻 gateway ctx.rs 装配块：loader 恒建（workspace 根 + workspace/skills
/// 两根，第三参 global_skills 传空串同 gateway）+ `agents.skills_disabled`
/// 禁用清单播种；registry 按 `workspace/config/config.skills.json` 在场+
/// 可解析装配，缺席/损坏 = None（search/install 诚实缺席，gateway 同语义）。
/// 同步纯函数（loader 构造与 config 读取均无阻塞 IO），三入口字面量同源。
pub(crate) fn maybe_skills_family(
    home: &std::path::Path,
    cfg: &nemesis_config::Config,
) -> (
    Option<std::sync::Arc<nemesis_skills::loader::SkillsLoader>>,
    Option<std::sync::Arc<nemesis_skills::registry::RegistryManager>>,
) {
    // BUG-20261230-011：skills.enabled 总闸（漏斗纪律——headless/ACP/mcp-serve
    // 三入口经本函数自动继承；false = 技能族不装配，与 gateway ctx.rs 同语义）。
    if !nemesis_config::resolve_skills_enabled(cfg) {
        tracing::info!(
            "[AgentFactory] Skills subsystem disabled (config.json: skills.enabled = false) — \
             skills tools not registered"
        );
        return (None, None);
    }
    let workspace_dir = crate::common::workspace_path(home);
    let workspace_str = workspace_dir.to_string_lossy().to_string();
    let global_skills_str = workspace_dir.join("skills").to_string_lossy().to_string();
    let loader = nemesis_skills::loader::SkillsLoader::new(&workspace_str, &global_skills_str, "");
    // #56 处置联动：config 预置禁用清单播种（与 gateway ctx.rs 同源）。
    loader.seed_disabled(&cfg.agents.skills_disabled);
    let registry = {
        // 委托 nemesis-path 唯一拼接点。
        let skills_config_path =
            nemesis_path::resolve_skills_config_path_in_workspace(&workspace_dir);
        if skills_config_path.exists() {
            match nemesis_utils::fsutil::read_config_string(&skills_config_path) {
                Ok(content) => {
                    match serde_json::from_str::<nemesis_skills::types::RegistryConfig>(&content) {
                        Ok(reg_config) => {
                            // BUG-20261230-012：config.skills.json 顶层 enabled 总闸
                            //（gateway 同语义；false = registry 不装配，loader 不受此键）。
                            if !reg_config.enabled {
                                tracing::info!(
                                    "[AgentFactory] Skills registry disabled (config.skills.json: \
                                     enabled = false) — find_skills/install_skill not registered"
                                );
                                None
                            } else {
                                Some(std::sync::Arc::new(
                                    nemesis_skills::registry::RegistryManager::from_config(
                                        reg_config,
                                    ),
                                ))
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                "[AgentFactory] Failed to parse skills config: {e} — skills \
                                 search/install disabled"
                            );
                            None
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "[AgentFactory] Failed to read skills config: {e} — skills search/install \
                         disabled"
                    );
                    None
                }
            }
        } else {
            None
        }
    };
    (Some(std::sync::Arc::new(loader)), registry)
}
