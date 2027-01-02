// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 agent_factory.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

/// 常驻 AgentLoop 统一工厂的最小差异面。
///
/// 项目 loop 与 agents 表记录（自建/main）loop 的装配体完全同源
/// （安全 8 层/estop/围栏/discipline 全生效），差异收敛为四个字段：
/// - `exec_root`：工作区锚（项目目录 / agent home / 主 workspace）
/// - `display_name`：日志与事件可观测名
/// - `checkpoint_key`：影子库键（logs/project_checkpoints/<key>）——项目
///   形态=project_id（存量连续性），记录形态=agent_id
/// - `instructions_trusted`：指令信任起点（注册表受信态 / 记录形态默认
///   verbatim——信任策略的运行时热更新仍锚各 loop 既有通道）
pub struct AgentLoopSpec {
    pub exec_root: std::path::PathBuf,
    pub display_name: String,
    pub checkpoint_key: String,
    pub instructions_trusted: bool,
    /// 记忆命名空间：空 = 主 workspace 域（main/项目镜像，增强内存
    /// 剥离维持）；`agents/<id>` = 自建 agent 独占域（增强内存挂本域
    /// manager，jsonl/向量库落 `memory/<ns>/`）。读取点在 memory 装配块
    /// 内（memory 关的收窄态只写不读，诚实 allow）。
    #[cfg_attr(not(feature = "memory"), allow(dead_code))]
    pub memory_namespace: String,
    /// 常驻路由身份解析闭包（None = 该形态不挂常驻——当前全部
    /// 形态都有解析谓词，None 仅出现在测试手搓 spec）。闭包在每次工具
    /// 调用时现查 agents 表（boot 时序：loop 建成早于实体 seed）。
    pub persistent_resolve:
        Option<std::sync::Arc<dyn Fn() -> Option<(String, std::path::PathBuf)> + Send + Sync>>,
    /// （三方复评）：记录级能力档位契约（`auto|mini|
    /// normal|big`，空 = auto = config 驱动，主/项目形态恒空零影响）。
    /// 非空时 build 侧解析成 [`nemesis_types::capability::ModelTier`] 后
    /// `set_tier_override` 钉死——config 重解析/换模型不覆盖记录档位。
    pub tier: String,
    /// tool_policy 折算的隐藏清单（deny ∪ hidden 原样，通配语义同
    /// `agents.hidden_tools`）。allow 白名单不再折入此表。
    pub tool_policy_hidden: Vec<String>,
    /// tool_policy allow 白名单原样。（二轮复评）：非空时
    /// build 侧 `set_tool_policy_allow` **直挂 loop 槽**（旧「注册面 ∖ allow」
    /// 折算取缔——折算只吃注册期快照，MCP 热加载的新工具漏拦；槽值双闸
    /// 每回合现读，动态新工具天然落闸）。空 = 无白名单语义。
    pub tool_policy_allow: Vec<String>,
    /// 人格目录覆盖（persona_refs `{"dir": <abs path>}`）。Some 时
    /// system prompt 的身份装配根用它（IDENTITY/SOUL 等从该目录读），
    /// workspace 根仍锚 exec_root（指令链/围栏不随人格目录走）。
    /// None = ContextBuilder 锚 exec_root（主/项目形态零变化）。
    pub persona_dir: Option<std::path::PathBuf>,
    /// per-agent 浏览器 profile 目录。Some = 本 loop
    /// 装配的 MCP server（配置 opt-in `browser_profile: true` 的浏览器类）
    /// spawn 时注入 `--user-data-dir <dir>`（登录态/cookie per-agent 隔离，
    /// 落 agent home browser-profile）。None = env 回落语义（主/项目形态
    /// 恒 None 零变化；selfbuilt 由 AgentLoopManager 按 agent home 赋值）。
    pub browser_profile: Option<std::path::PathBuf>,
    /// （项目 home 收编）：项目 agent home 目录（agents 表
    /// `home_path`，Bot 域数据根）。Some = 围栏第二根 + 记忆/plan/checkpoint
    /// 落 home；None = 全部缺席（主/记录形态零变化；项目形态记录缺位时
    /// 也为 None——agents 记录是增强面，缺位 warn 降级不拒建 loop）。
    pub agent_home: Option<std::path::PathBuf>,
    /// （围栏多根，2026-11-19 D 批）：项目注册表 `extra_dirs`（canonical
    /// 绝对路径）——boundary.extra_roots 追加注入 + executor 子进程 env
    /// 透传（开关两侧围栏同根）+ checkpoint 扩展根（统一围栏批次 3 起：
    /// git 后端逐根独立影子树，rewind 一并回退——根集合单一真相源见
    /// `agent_factory::shared::checkpoint_extra_roots`）。诚实边界：不进
    /// 前端文件树。非项目形态 = 空。
    pub extra_dirs: Vec<std::path::PathBuf>,
    /// 子代理可见性：本 loop 的宿主形态标识——`project:{id}`（项目
    /// loop）/ `agent:{id}`（记录/自建 loop）/ `main`（主 loop，不经 spec
    /// 构建）。子代理注册表 `loop_origin` 字段的赋值源：详情视图按它区分
    /// 「哪个宿主派发的子代理」，项目页/agent 页过滤台账用。
    pub loop_origin: String,
    /// 宿主行为契约尾注（桌宠对话窗批 3）：非空 = 追加到 system prompt
    /// 全文尾部（独立 "---" 段落形态，随会话冻结、prompt cache 语义不
    /// 变；不进构成计量 split——契约行是行为约束不是身份段）。空 = 零
    /// 变化（主/项目/记录形态恒空）。
    pub prompt_suffix: String,
}

impl AgentLoopSpec {
    /// 项目注册表条目 → 规格（语义零变化；checkpoint 键=project_id
    /// 保存量影子库连续）。
    pub fn from_project(project: &crate::projects::registry::ProjectEntry) -> Self {
        // 项目镜像记录（kind=project + project_id 匹配）——记录由
        // sync_project_agents 物化，exec_root=项目目录。字段先克隆进
        // 'static 闭包（借用不能跨出工厂函数）。
        let project_id = project.id.clone();
        // 子代理可见性：宿主形态标识（先算——project_id 随后 move
        // 进 persistent_resolve 闭包）。
        let loop_origin = format!("project:{project_id}");
        // （项目 home 收编）：项目镜像记录现查一次拿 home_path。
        // 时序保证：sync_project_agents 先于项目 loop 构建——gateway boot
        // 在 agents seed（install_manager + 批量 sync）之后才 start_all
        // （真机 E2E 返工：此前 start_all 先于 seed，boot 期查询恒落空）；
        // 运行期 projects.create 走 spawn_project 内置 per-entry sync。
        // 记录缺位（seed warn 降级 / tasks.db 打不开）= None，装配侧
        // warn + home 面全部缺席（围栏单根 / 记忆剥离 / plan 落项目目录
        // 旧行为），不拒建 loop。
        let agent_home = crate::agents::manager().and_then(|mgr| {
            mgr.list().ok()?.into_iter().find_map(|rec| {
                let matched = rec.kind == nemesis_taskstore::agents::kind::PROJECT
                    && rec.project_id.as_deref() == Some(project_id.as_str());
                if !matched {
                    return None;
                }
                if rec.home_path.is_empty() {
                    None
                } else {
                    Some(std::path::PathBuf::from(rec.home_path))
                }
            })
        });
        Self {
            exec_root: project.path.clone(),
            display_name: project.name.clone(),
            checkpoint_key: project.id.clone(),
            instructions_trusted: project.instructions_trusted,
            memory_namespace: String::new(),
            persistent_resolve: Some(persistent_resolve_by(move |rec| {
                rec.kind == nemesis_taskstore::agents::kind::PROJECT
                    && rec.project_id.as_deref() == Some(project_id.as_str())
            })),
            // 项目镜像形态零差异（tier/tool_policy/persona 是 selfbuilt
            // 记录的契约面，项目镜像不带）。
            tier: String::new(),
            tool_policy_hidden: Vec::new(),
            tool_policy_allow: Vec::new(),
            persona_dir: None,
            // 项目 loop 共享形态（浏览器 profile 不 per-project）。
            browser_profile: None,
            agent_home,
            // 围栏多根：注册表 extra_dirs 原样透传（canonical 字符串 →
            // PathBuf；校验/去重在 add_project_dir 落盘前已保证）。
            extra_dirs: project
                .extra_dirs
                .iter()
                .map(std::path::PathBuf::from)
                .collect(),
            loop_origin,
            prompt_suffix: String::new(),
        }
    }

    /// agents 表记录 → 规格。checkpoint 键=project_id（项目镜像形态保
    /// 连续）否则 agent_id；`instructions_trusted` 默认 verbatim（记录是
    /// bot 管理的身份，home 由本系统物化；项目注册表的信任策略不经本
    /// 路径——那由 from_project 承载）。记忆命名空间按记录走（selfbuilt
    /// = `agents/<id>`，project 镜像 = 空）。
    ///
    /// （三方复评）：tier/tool_policy/persona_refs
    /// 全量映射进 spec（消费面 [`AgentLoopManager`] 落地，生产调用方
    /// 在场；键选择规则由 projects_factory_tests 的 `spec_from_record`
    /// 两则钉住）。
    pub fn from_record(record: &nemesis_taskstore::AgentRecord) -> Self {
        // 记录形态按 agent_id 精确解析（记录即身份真相源）。id 先克隆
        // 进 'static 闭包（同 from_project）。
        let agent_id = record.agent_id.clone();
        let (tool_policy_hidden, tool_policy_allow) = tool_policy_fold(&record.tool_policy);
        Self {
            exec_root: std::path::PathBuf::from(&record.exec_root),
            display_name: record.name.clone(),
            checkpoint_key: record
                .project_id
                .clone()
                .unwrap_or_else(|| record.agent_id.clone()),
            instructions_trusted: true,
            memory_namespace: record.memory_namespace.clone(),
            persistent_resolve: Some(persistent_resolve_by(move |rec| rec.agent_id == agent_id)),
            tier: record.tier.clone(),
            tool_policy_hidden,
            tool_policy_allow,
            persona_dir: persona_dir_from_refs(&record.persona_refs),
            // 记录映射不携带（workspace 根不在记录视野内）——selfbuilt
            // 由 AgentLoopManager 按 agent home 赋值（nemesis-path 单一
            // 派生式 `resolve_agent_browser_profile_in_workspace`）。
            browser_profile: None,
            // 记录形态（selfbuilt/main）不设第二根——selfbuilt 的 home
            // 就是 exec_root（两根重合无意义），main 无 home 语义。
            agent_home: None,
            // 记录形态无多根（注册表 extra_dirs 是项目形态专属契约）。
            extra_dirs: Vec::new(),
            loop_origin: format!("agent:{}", record.agent_id),
            prompt_suffix: String::new(),
        }
    }
}
/// 项目围栏放行根清单**单一真相源**（gateway 侧 boundary 与 executor 子
/// 进程围栏两侧同源消费；2026-12-25 提交前复审 F8 根治）。
///
/// 项目 loop 的围栏 root = 项目目录，主 workspace 侧的 Bot 域放行根全靠
/// 这份清单。此前两侧各自手拼：executor 侧漏了 `<ws>/agents/`（会话资产
/// 区树）——项目 loop 开 executor 分离时，子进程内对该树的写/exec cwd 被
/// 拒（gateway 侧放行、子进程拒绝，两侧围栏不同根）。提为单函数后两侧
/// 消费点共用，加根必须两侧同时生效（回归锁 = projects_factory_tests
/// 的 `project_fence_base_roots_single_source_order`）。
///
/// 顺序即透传顺序：agent_home 打头（overlay/会话域）、`<ws>/agents/`
/// 会话资产区树次之、注册表 extra_dirs 最后。知识库配对双根**不在本
/// 函数**：executor 侧由 `build_executor_channel_with_extra_roots` 从
/// 句柄单源派生（还要带 knowledge_config_path env），boundary 侧组装点
/// 自行 extend——两侧机制刻意不同，不强行合一。
pub fn project_fence_base_roots(
    agent_home: Option<&std::path::Path>,
    workspace_dir: &std::path::Path,
    extra_dirs: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = agent_home
        .into_iter()
        .map(std::path::Path::to_path_buf)
        .collect();
    // 会话资产区树（2026-11-16 污染修复配套）：home 锚主 workspace 后，
    // plan 产物 / 图片产物 / 模型显式写自家 home 都在主 ws `agents/` 下
    // ——围栏放行该树（Bot 可自改的数据域，与项目 agent home 同语义域；
    // 边界仍在主 workspace 内）。
    let agents_root = nemesis_path::resolve_agents_root_in_workspace(workspace_dir);
    roots.push(agents_root);
    // 围栏多根（2026-11-19 D 批）：注册表 extra_dirs 追加放行（canonical
    // 校验在 add_project_dir 落盘前已保证——这里信任注册表，主根/重叠
    // 检测不重跑；spec 侧已是 PathBuf 形态，registry 的 String 形态在
    // AgentLoopSpec::from_project 完成转换）。
    roots.extend(extra_dirs.iter().cloned());
    roots
}

/// 统一常驻 loop 工厂（项目 loop 与 agent 记录 loop 同源）。
///
/// 差异面全部来自 [`AgentLoopSpec`]；其余装配（config 解析、安全 8 层、
/// estop、围栏强制 restrict、discipline、checkpoint 影子库、事件 hook）
/// 与主 loop 同一构造链。
pub fn build_agent_loop_from_spec(
    shared: &Arc<SharedResources>,
    spec: &AgentLoopSpec,
    session_store: Arc<nemesis_agent::session::SessionStore>,
) -> Result<Arc<nemesis_agent::r#loop::AgentLoop>> {
    use nemesis_agent::r#loop::AgentLoop;
    use nemesis_agent::types::AgentConfig;

    // 路径注册时已 canonicalize，这里只做存在性防御——目录消失诚实报错
    // （manager 侧 warn + skip，不炸 gateway）。
    if !spec.exec_root.is_dir() {
        anyhow::bail!("执行根目录不存在或不可用: {}", spec.exec_root.display());
    }
    let project_dir = spec.exec_root.clone();

    // （项目 home 收编 → 惰性物化 2026-11-30）：home 目录**不再预建**——
    // 三件资产柜（plans/checkpoints/memory）各自由首次真实资产写入落盘：
    // write/edit 落盘前 create_dir_all(parent)、checkpoint persist/init_shadow
    // mkpath、memory 域写时建目录（懒建安全性逐路径核实）。None = 非项目
    // 形态（主/记录）零变化。项目「注册 ≠ 有目录」：projects.create 只
    // 登记记录（tasks.db agents 表），目录等第一次资产写入才出现。
    let agent_home = spec.agent_home.clone();

    // 1. config.json + 模型解析：与主 loop 同源（同一 config.json 唯一依据）。
    //    模型热切（修订）：spawn 后不再"重启才生效"——
    //    models.set_default / agent start 经 ProjectsBridge::reload_provider_all
    //    调 ProjectLoopManager::reload_providers 对在跑项目 loop 热换 provider
    //    （与主 loop 的 runtime swap 同构）。
    let config_path = shared.home.join("config.json");
    // 会话独立配置 overlay（项目会话独立配置分层装载批 2）：项目臂
    // agent_home 在场时 overlay = <agent_home>/config/config.json（
    // nemesis-path 单一派生式；文件缺席 = 惰性物化合法态，与主档零漂移
    // 同语义；在场 = 深合并 overlay 优先）。selfbuilt/记录臂 agent_home
    // = None = 无 overlay 面（字节同旧行为）。合并语义单一真相源 =
    // nemesis-config merge_config_values（装配面与热载面同源）。
    let config_overlay_path = agent_home
        .as_ref()
        .map(|h| nemesis_path::config_overlay_path_in_agent_home(h));
    let cfg = nemesis_config::load_config_layered(&config_path, config_overlay_path.as_deref())
        .map_err(|e| anyhow::anyhow!("Failed to load config: {}", e))?;
    let llm_ref = nemesis_config::get_effective_llm(Some(&cfg));
    // 装配守卫④：同 build_agent_loop——utility/classifier
    // 条目 loud 拒绝走 NullProvider 降级臂。
    let assembly = match nemesis_config::ensure_conversation_role(&cfg, &llm_ref) {
        Err(e) => Err(e),
        Ok(()) => nemesis_config::resolve_model_config(&cfg, &llm_ref).map_err(|e| e.to_string()),
    };
    let (resolution, _resolve_degraded) = match assembly {
        Ok(r) => (r, None),
        Err(e) => {
            warn!(
                "[AgentFactory] Failed to resolve model '{}': {} — 无 LLM 降级装配（NullProvider）",
                llm_ref, e
            );
            (
                nemesis_config::ProviderResolution {
                    model_name: llm_ref.clone(),
                    ..Default::default()
                },
                Some(e.to_string()),
            )
        }
    };
    let model_name = resolution.model_name.clone();

    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: resolution.proxy.clone(),
        stream_mode: resolution.stream_mode.clone(),
        cache_breakpoints: resolution.cache_breakpoints,
        extra_body: resolution.extra_body.clone(),
        llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
        api_key: resolution.api_key.clone(),
        api_base: resolution.api_base.clone(),
        workspace: project_dir.to_string_lossy().to_string(),
        connect_mode: resolution.connect_mode,
        protocol: resolution.protocol.clone(),
        timeout_secs: resolution.timeout_secs,
        account_id: String::new(),
        headers: HashMap::new(),
    };
    // 双击直启 goal：项目 loop 装配 or_null（主实例无模型时项目 loop 照建）。
    let (provider, create_warn) = nemesis_providers::factory::create_provider_or_null(&factory_cfg);
    if let Some(w) = create_warn {
        warn!(
            "[AgentFactory] Project agent provider create failed: {} — NullProvider 装配",
            w
        );
    }
    // BUG-20261216-023：初装与热换同源——两臂统一先包 `fallback_to` 链
    //（热换臂 reload_providers 同批已修；初装裸钉 = 首次 set_default 前
    // 项目 loop 无链）。
    // BUG-20261226-046：链包装提升到分臂之前——跟随臂（selfbuilt 记录
    // loop）的捕获降级态（槽空 = 从未 set_default 热切，启动不写槽）
    // 同样裸奔，与集群 loop 同族面。
    let provider =
        crate::agent_factory::wrap_fallback_chain(&cfg, &model_name, &project_dir, provider);
    let provider_arc: Arc<dyn nemesis_providers::router::LLMProvider> =
        if spec.loop_origin.starts_with("project:") {
            // 项目 loop：models.set_default 经 ProjectsBridge::reload_provider_all
            // 热换（重建保项目语境）——钉扎具体 provider。（判别式用
            // loop_origin 宿主形态标识，不用 agent_home——项目镜像记录
            // 缺位时 agent_home 也是 None，歧义。）
            provider
        } else {
            // BUG-20261212-105：记录 loop（selfbuilt）模型热切漏臂——provider
            // 装配期钉死，统一默认槽跟随不到（AGENTS bridge 无 reload 通路）。
            // 同 cluster.rs 方案A 用 default_following 包装，set_default 的
            // default_slot::swap 自动到达（09-22 集群事故同根修形）。
            nemesis_providers::default_slot::default_following(
                provider,
                &model_name,
                &factory_cfg.llm_ref,
            )
        };

    // 2. 轻量基线 system prompt：项目目录自身的 IDENTITY/SOUL（若用户放置），
    //    不 load_skills（skills 是主 workspace 资产，边界不进项目 loop）。
    //    prompt 体系与主 loop 同一开关（agents.prompt_system）。
    let prompt_system = nemesis_agent::prompt::PromptSystem::from_config(&cfg.agents);
    let (mut system_prompt, prompt_split) = {
        // persona_dir 覆盖在场 = 身份装配根换人格目录（IDENTITY/SOUL
        // 等从该目录读）；workspace 指令链/围栏仍锚 exec_root（下方
        // set_workspace_root 不受影响）。目录缺席 → ContextBuilder 自然
        // 回落空身份（软引用语义，不因人格目录缺席拒绝装配）。
        let prompt_root = spec.persona_dir.as_deref().unwrap_or(project_dir.as_path());
        let mut context_builder = nemesis_agent::context::ContextBuilder::new(prompt_root);
        // （项目 home 收编）：人格顺序拼接 home → 项目目录
        // （单一文件拆两份，两段都渲染、不合并不去重）。override
        // 只作用于 bootstrap 六文件——prompt_root/记忆模板/skills 目录/
        // workspace 显示等其余段零变化。
        if let Some(ref home) = agent_home {
            context_builder.set_bootstrap_roots(vec![home.clone(), project_dir.clone()]);
        }
        context_builder.set_prompt_system(prompt_system);
        context_builder.build_system_prompt_with_sections(false)
    };
    // 宿主行为契约尾注（spec.prompt_suffix 非空时）：独立 "---" 段落
    // 追加全文尾部——随会话冻结、prompt cache 前缀语义不变（首请求
    // tail 有差，后续轮前缀命中不受影响）。
    if !spec.prompt_suffix.is_empty() {
        system_prompt.push_str("\n\n---\n\n");
        system_prompt.push_str(&spec.prompt_suffix);
    }
    info!(
        project = %spec.display_name,
        "[AgentFactory] project system prompt built ({} chars, prompt_system={:?})",
        system_prompt.len(),
        prompt_system
    );

    // 3. AgentConfig + tier（与主 loop 同一解析链）。
    let cfg_json: serde_json::Value = nemesis_utils::fsutil::read_config_string(&config_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Null);
    let resolved_tier = nemesis_types::capability::resolve_active_tier(&cfg_json, &model_name);
    let agent_config = AgentConfig {
        model: model_name.clone(),
        system_prompt: if system_prompt.is_empty() {
            None
        } else {
            Some(system_prompt)
        },
        system_prompt_split: Some(prompt_split),
        max_turns: crate::agent_factory::max_turns_from_config(
            cfg.agents.defaults.max_tool_iterations,
        ),
        tools: Vec::new(),
        tool_fence_profession: None,
        models: std::collections::HashMap::new(),
    };

    let max_continuation_permits = cfg.agents.defaults.max_continuation_permits.max(0) as usize;
    let concurrent_mode = nemesis_agent::r#loop::parse_concurrent_mode(
        &cfg.agents
            .defaults
            .concurrent_request_mode
            .trim()
            .to_lowercase(),
    );
    let queue_size = cfg.agents.defaults.queue_size.max(1) as usize;
    let mut agent_loop = AgentLoop::new_bus(
        Box::new(ProviderAdapter::new(
            provider_arc.clone(),
            model_name.clone(),
        )),
        agent_config,
        shared.agent_outbound_tx.clone(),
        concurrent_mode,
        queue_size,
        max_continuation_permits,
    );
    // 项目 loop 与主 loop 同源路由 config（web 会话键预置
    // agent: 前缀走 honor 分支不受影响；缺省 = 硬编码默认同形零回归）。
    agent_loop.set_route_resolver(build_route_resolver(&cfg));
    // config 侧 identity_links 已 BTreeMap 化（BUG-20261122-045 字节确定性），
    // routing 运行时链保持 HashMap（读侧 session_key 已排序兜底），显式收集桥接。
    agent_loop.set_identity_links(cfg.session.identity_links.clone().into_iter().collect());
    // D-4（多会话并行清账）：项目 loop 同主 loop——并发 turn
    // 上限安全阀（同会话仍串行）。
    agent_loop.set_max_concurrent_turns(cfg.agents.defaults.max_concurrent_turns.max(0) as usize);
    agent_loop.set_tier(resolved_tier);
    // 会话独立配置 overlay 绑定（分层装载批 2）：**先 overlay 后
    // config_path**——两序都安全（两个 setter 各自 force 重发布，合并
    // 视图从当前双路径现算）；主档路径随后绑定把首次发布一并完成。
    agent_loop.set_config_overlay_path(config_overlay_path.clone());
    agent_loop.set_config_path(config_path.clone());
    // 安全分级：项目 loop 同主 loop——默认对话模式按档位（strict → plan）。
    super::apply_default_chat_mode(&agent_loop, &cfg);
    // （凭据 vault）：项目 loop 同款 broker 注入（未
    // install = None 零回归；config 与主 loop 同一份）。provider_reloader
    // 注入已随凭据卡撤除（BUG-20261123-012）。
    #[cfg(feature = "security")]
    if let Some(broker) = crate::security::credential_broker::current() {
        agent_loop.set_credential_broker(broker);
    }
    // per-agent 浏览器 profile（spec 携带；须在
    // enable_mcp_reload 之前——装配期随 manager 转 MCP spawn 链）。None =
    // 主/项目形态零变化。
    agent_loop.set_browser_profile(
        spec.browser_profile
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
    );
    // 记录级 tier 钉死（spec.tier 非空且非 auto）。Some = 记录是唯一
    // 权威定义——refresh_active_tier 短路，config 重解析/换模型不覆盖记录
    // 档位；脏值 loud warn 回落 config 驱动（不炸装配）。
    let spec_tier = spec.tier.trim();
    if !spec_tier.is_empty() {
        match serde_json::from_value::<nemesis_types::capability::ModelTier>(
            serde_json::Value::String(spec_tier.to_string()),
        ) {
            Ok(t) if !t.is_auto() => agent_loop.set_tier_override(Some(t)),
            Ok(_) => {} // auto = config 驱动（与空串同义）
            Err(_) => warn!(
                "[AgentFactory] spec tier '{}' 非法（auto|mini|normal|big）— 回落 config 驱动",
                spec_tier
            ),
        }
    }
    // prompt-pack pro：项目 loop 与主 loop 同一开关、同一描述档位链。
    agent_loop.set_prompt_system(prompt_system);
    #[cfg(feature = "lsp")]
    agent_loop.set_lsp_manager(shared.lsp_manager.clone());
    // 批次 4（LSP 多根单会话化）：项目目录 + 注册表 extra_dirs 追加进
    // LSP folder 注册表（与 gateway 启动期注册的主 workspace 根同注册集
    // ——每语言单会话跨 loop 共享）。与 workspace_extra_dirs 同口径：只
    // 进用户域目录，不碰 Bot 域内部放行根。
    // 补发缺口修复（2026-12-25）：新增根对**全部活会话**补发
    // didChangeWorkspaceFolders（此前「动态臂补发」承诺不覆盖本注册臂
    // ——运行中 projects.create 建项目 loop 时若语言会话已活，项目根永远
    // 不送达，根敏感服务器按未知根降级作答）。本工厂是同步 fn：注册表
    // 操作同步落，补发 spawn 派发（装配恒在 tokio 运行时内——gateway
    // 启动/运行期 loop 重建/测试；罕见无运行时形态注册表照常、补发诚实
    // 跳过，spawn 时全量下发注册集兜底）。
    #[cfg(feature = "lsp")]
    {
        let mut lsp_folders = vec![project_dir.clone()];
        lsp_folders.extend(spec.extra_dirs.iter().cloned());
        let lsp_manager = shared.lsp_manager.clone();
        let added = lsp_manager.register_folders(&lsp_folders);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move { lsp_manager.notify_folders_added(&added).await });
        }
    }
    // （聊天切会话竞态）：项目 loop 同样注入环尾 seq 查询——
    // 项目会话在 Dashboard 侧切换/轮询的竞态面与主会话完全同构。
    agent_loop.set_chat_seq_lookup(std::sync::Arc::new(nemesis_web::chat_event_log::latest_seq));
    // 价目表注入（context_window）——共享主 workspace data 目录。
    match nemesis_data::PricingStore::open(&nemesis_path::workspace_data_dir(&shared.home)) {
        Ok(store) => agent_loop.set_pricing_store(std::sync::Arc::new(store)),
        Err(e) => tracing::warn!(
            error = %e,
            "[AgentFactory] project loop pricing store open failed; context_window L2 disabled"
        ),
    }
    // 自定义 slash 命令表：用户级资产，锚主 workspace（与主 loop 同一份）。
    agent_loop.set_commands_path(nemesis_path::resolve_commands_config_path_in_workspace(
        &shared.workspace_dir(),
    ));
    // 内建示例管线插件 + 工具事件观察 hook（与主 loop 同一 broadcast 通道，
    // Dashboard tool_event 卡片对项目会话同样可见——事件带 session 身份，
    // 前端按会话过滤，不串台）。
    agent_loop.add_tool_hook(nemesis_agent::hooks::metrics_plugin_slot().clone());
    if let Some(tx) = shared.agent_event_tx.clone() {
        // goal 证据捕获槽（提案式评估闸 P2）：项目 loop 与评估引擎共用
        // 同一注册表 Arc（会话键天然隔离）；非 goals 构建 = None（零捕获）。
        #[cfg(feature = "goals")]
        let goal_material_slot = shared.goal_material.clone();
        #[cfg(not(feature = "goals"))]
        let goal_material_slot = None;
        agent_loop.add_tool_hook(std::sync::Arc::new(
            // BUG-20261118-090：预览走出侧复扫同源净化（同主 loop）。
            nemesis_agent::tool_event_hook::ToolEventHook::new_with_sanitizer(
                tx,
                agent_loop.work_recorder(),
                agent_loop.output_preview_sanitizer(),
                agent_loop.wip_journal(),
                goal_material_slot,
            ),
        ));
    }
    agent_loop.set_agent_event_tx(shared.agent_event_tx.clone());
    // 项目 loop 同挂会话统计 sink（项目会话同账本）。
    agent_loop.set_session_stats_sink(
        shared
            .session_stats
            .clone()
            .map(|a| a as std::sync::Arc<dyn nemesis_agent::SessionStatsSink>),
    );
    // 项目 loop 同样接 present_plan——项目会话的 plan 模式
    // 经 chat.set_mode 按 loop 路由，审批卡（question broker 全局单例）与
    // mode 翻转都锚本 loop 的共享句柄。
    let project_plan_present = Arc::new(nemesis_agent::loop_tools::PlanPresentHandle {
        broker: shared.question_slot.clone(),
        mode: agent_loop.mode_arc(),
        agent_event_tx: shared.agent_event_tx.clone(),
        verdicts: Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new())),
    });
    agent_loop.set_plan_present_handle(project_plan_present.clone());
    // spill 锚主 workspace（定位器给用户看；写侧围栏只拦
    // write/edit/append，read 不受限，跨根定位器项目 loop 也读得到）。
    // 清扫任务不重复起——主 loop 侧唯一持有。
    let spill_root =
        nemesis_path::resolve_spill_dir_in_workspace(&nemesis_path::workspace_dir(&shared.home));
    agent_loop.set_spill_root(spill_root);
    // B3 压缩工件化：项目 loop 同主 workspace 锚（档案在主 workspace
    // logs/ 下——项目目录是用户真实工作树，资产区树不落进去）。
    agent_loop.set_compaction_archive_root(
        nemesis_path::resolve_compaction_archive_dir_in_workspace(&nemesis_path::workspace_dir(
            &shared.home,
        )),
    );
    // 指令链（AGENTS.md/CLAUDE.md）根锚项目目录——项目可带自己的指令
    // 文件，与主 workspace 互不影响。
    agent_loop.set_workspace_root(project_dir.clone());
    // 项目附加放行目录清单（2026-12-08）：仅把用户注册表 extra_dirs 注入
    // loop 单一真相源（每轮 # Environment 快照与越界拒绝纠偏共用），绝不
    // 把 Bot 域内部放行根（agent_home / <ws>/agents / 知识库根）暴露给模型。
    if !spec.extra_dirs.is_empty() {
        agent_loop.set_workspace_extra_dirs(spec.extra_dirs.clone());
    }
    // 会话资产区根（2026-11-16 污染修复）：**主 workspace 锚**——项目
    // loop 的 workspace_root 是项目目录（用户真实工作树），`agents/<id>/
    // home` 资产树不得落进去；uploads/plans/hydrate/图片/记忆域五族消费
    // 统一走 loop 的 session_homes_root（本注入是唯一裁决点）。
    agent_loop.set_session_home_root(shared.workspace_dir().to_path_buf());
    // 用户画像存储根（2026-11-24 项目会话画像注入缺口修复）：**主
    // workspace 锚**——项目 loop 的 workspace_root 是项目目录（上面两行），
    // 画像资产 `config/user_profile.json` 在主 workspace；不注入 = 项目
    // 会话读项目目录下的画像文件（永不存在）→ 画像段恒空不注入。
    agent_loop.set_profile_root(shared.workspace_dir().to_path_buf());
    // 用户画像 scope（双 scope 拆分 2026-11-25）：项目会话注入**项目**
    // 画像（`config/user_profile_project.json`，仍在主 workspace 根）；
    // 对话会话的对话画像不受影响（scope 按 loop 归属分流）。
    agent_loop.set_profile_scope(nemesis_agent::r#loop::ProfileScope::Project);
    // vault 域绑定 sidecar 权威路径（修复 2026-11-11）：**主 workspace
    // 锚**——项目 loop 的 workspace_root 是项目目录（上面一行），不可作
    // 推导根；恒走 SharedResources 单一推导点（与 CLI 写入侧同点）。
    agent_loop.set_vault_domain_config_path(shared.vault_domain_config_path());
    // （项目 home 收编）：plan 模式产物根 = `<agent_home>/
    // plans`（项目目录/plans 高危禁写，计划产物只落 Bot 域 home）。
    // home 缺席（记录缺位降级形态）= 不注入，回落 workspace_root/plans
    // 旧行为。
    if let Some(ref home) = agent_home {
        agent_loop.set_plan_products_root(home.join("plans"));
    }
    // 指令信任档解析——注册表条目受信（缺省）= verbatim
    // （主循环行为）；未受信按 config projects.instruction_trust 全局策略
    // 降级（annotate=横幅 / isolated=整段跳过）。运行中 `projects.trust`
    // 经 ProjectsBridge 热更新本 loop，装配值只是起点。
    let instruction_trust = if spec.instructions_trusted {
        nemesis_agent::workspace_instructions::InstructionTrust::Trusted
    } else {
        nemesis_agent::workspace_instructions::InstructionTrust::from_policy(
            cfg.projects
                .as_ref()
                .map(|p| p.instruction_trust.as_str())
                .unwrap_or_default(),
        )
    };
    agent_loop.set_instruction_trust(instruction_trust);
    agent_loop.set_snapshot_role(&cfg.agents.defaults.snapshot_role);
    // forge 记录面（BUG-20261216-002）：AgentLoop::new 恒 forge:None
    // （loop.rs 构造不消费 tool_config.forge），唯一入口是 late-binding
    // setter——与主 loop 装配（agent_factory/main.rs）同款。漏接时
    // tool_dispatch/run_loop 的记录守卫 `if let Some(ref forge)` 静默
    // 跳过零日志，项目会话/自建 agent 工具调用一条不记。is_enabled()
    // 热读 config.forge.json 主开关，开关关时行为与旧剥离形态一致。
    #[cfg(feature = "forge")]
    {
        if let Some(ref forge) = shared.forge {
            agent_loop.set_forge(forge.clone());
        }
    }
    // 急停：绑同一个 Arc——estop 触发连项目 loop 一起冻结（手验项）。
    agent_loop.set_estop(shared.estop.clone());
    // 语音 realtime：项目会话同样可发起语音对话（接力注册经
    // resolve_session_loop 路由到项目 loop）；热态装载幂等，voice_prompt
    // 旗与主 loop 共享同一 Arc 镜像。
    nemesis_web::voice_relay::init_realtime_hot(&shared.workspace_dir().join("config"));
    agent_loop.set_voice_prompt(nemesis_web::voice_relay::voice_prompt_flag());
    // 件4：纪律闭环——项目 loop 同款（workspace
    // 锚项目目录：声明/证伪产物随项目变更集，评审可）。
    if cfg.agents.discipline.enabled {
        let discipline_state = nemesis_agent::discipline::DisciplineState::new(
            true,
            project_dir.clone(),
            // BUG-20261206-079：围栏档位联动（raw resolver，与主 loop 同款
            // ——此前 typed 字段缺席恒 true，off 档不联动）。
            nemesis_config::resolve_restrict_to_workspace_raw(Some(&cfg_json)),
        );
        discipline_state.set_estop(shared.estop.clone());
        agent_loop.add_tool_hook(Arc::new(
            nemesis_agent::discipline::DisciplineGateHook::new(discipline_state.clone()),
        ));
        // 证伪 hook 装配单一真相源（BUG-20261107-001 横扫补齐后收口；
        // 项目会话不是安全旁路）。
        super::attach_discipline_falsification_hook(&agent_loop, &discipline_state, shared);
        agent_loop.set_discipline(discipline_state);
    }
    // Class A 根修：安全 8 层管线与 gateway 同源是硬约束
    // （headless/ACP/项目会话都不是安全旁路）。此前项目 loop 漏注入 → 工具
    // dispatch 完全绕过管线（注入检测/ABAC/凭据/DLP/病毒扫描/审计链全跳
    // 过，审批 ask 永不触发）。plugin 是共享 Arc：auditor 的审批 manager /
    // guardian judge 也是 plugin 级装配，随本注入一并生效。
    #[cfg(feature = "security")]
    {
        // off 档 loop 级裁决（2026-12-02 安全档位批）：与主/集群 loop 同源
        // 单点（loop_security_enabled）——off 期间新建的项目 loop 同样不挂
        // 管线。既有项目 loop 的档位热生效由 level_set / persona.activate
        // 的 apply 臂联动重启（2026-12-05 缺口修复：restart_all_loops
        // stop+spawn 全量重建，本裁决在重建构造期生效）；gateway 重启兜底。
        if super::loop_security_enabled(shared)
            && let Some(ref plugin) = shared.security_plugin
        {
            agent_loop.set_security_plugin(plugin.clone());
        }
        // 免打扰运行时态挂项目 loop（同主 loop——项目会话不是安全旁路，
        // 免打扰也不旁路）。槽未装配 = None = 现行为。
        if let Some(state) = nemesis_web::handlers::security::approval_auto_state() {
            agent_loop.set_approval_auto_approve(state);
        }
        // 凭据免打扰运行时态挂项目 loop（同主 loop；2026-11-23 ABCD
        // 批 A）。槽未装配 = None = 卡路径照旧。
        if let Some(state) = nemesis_web::handlers::vault::credential_auto_state() {
            agent_loop.set_credential_auto_approve(state);
        }
    }
    // small_model 杂务通道与主 loop 同配置。（2026-11-20 C2 热生效语义：
    // 单一真相源 resolve_small_model_slot + 热换 resolver 注入——项目
    // loop 的 config 新代发布同样热换，与主 loop 同源生效。）
    if let Some(small_ref) = cfg
        .agents
        .small_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some((provider, name)) = resolve_small_model_slot(&cfg, small_ref, &project_dir)
    {
        agent_loop.set_small_model_with_ref(Some((provider, name)), small_ref);
        // warn（解析/构造失败）已在 resolve_small_model_slot 内打出。
    }
    {
        let ws = project_dir.to_string_lossy().to_string();
        agent_loop.set_small_model_resolver(std::sync::Arc::new(
            move |cfg: &nemesis_config::Config, small_ref: &str| {
                resolve_small_model_slot(cfg, small_ref, std::path::Path::new(&ws))
            },
        ));
    }
    // cc_hooks 与主 loop 同一份 workspace config 目录（用户级 hook 方言
    // 跨项目一致）；相对路径锚项目目录。恒建桥（即刻生效语义，同主 loop）。
    let ws_config_dir = nemesis_path::workspace_config_dir(&shared.workspace_dir());
    // 件2：桥句柄提升到构建作用域——spawn 闭包发 SubagentStart/Stop 用。
    let bridge =
        nemesis_agent::cc_hooks::CcHookBridge::load_from_dir(&ws_config_dir, project_dir.clone());
    agent_loop.set_cc_hooks_bridge(std::sync::Arc::clone(&bridge));
    let project_cc_bridge: Option<std::sync::Arc<nemesis_agent::cc_hooks::CcHookBridge>> =
        Some(std::sync::Arc::clone(&bridge));
    bridge.register(&agent_loop);
    // Todo 收尾提醒：同主 loop——项目会话正是 todowrite 忘
    // 收尾的重灾区。todo 是 bot 域会话态数据，锚主 workspace（与下方
    // TodoToolConfig 同根；不落用户项目工作树）。注册在用户 hooks 桥
    // 之后（用户脚本优先）。
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(nemesis_agent::TodoCloseoutHook::new(
        shared.workspace_dir(),
    )));

    // 4. Session store：共享主 loop 的同一 Arc（存储全局集中、会话隔离靠
    //    session_key；清扫任务主 loop 侧唯一持有，这里不重复起）。
    agent_loop.set_session_store(session_store);

    // 5. Workspace state manager：**不装配**（保持 None——其唯一消费点是
    //    record_last_channel/last_chat_id 崩溃恢复，主 loop 概念；装配会在
    //    用户项目目录急切创建 {project}/state/，违反「用户仓库不容污染」。
    //    AgentLoop 对 None 优雅降级，零风险）。

    // 6. 工具注册：主配置构造后字段覆盖（项目锚 + 剥离三资产件套）。
    // 知识库重定向（天工系统 v1，2026-11-26；项目臂 2026-12-01）实体
    // 分臂：selfbuilt agent（loop_origin="agent:{id}"）配置落
    // `<主workspace>/agents/agent/{id}/home/config/config.knowledge.json`
    // （正规落点，与人格/记忆资产同 home 域）；项目 loop
    // （"project:{id}"）配置落项目镜像 home 同款路径（镜像记录
    // home_path = resolve_agent_home_in_workspace 派生点，经 home 域
    // 构建器直读；镜像记录缺位降级 agent_home=None = 功能不存在，
    // 行为与引入前一致——与 from_project 降级口径同源）。主 loop 形态
    // （workspace config 落点）在 main.rs 装配臂。声明注入 / 围栏双根
    // / 工具重定向全部从句柄单源派生（下方消费点零改动）——句柄一接
    // 全通。
    let knowledge_handle = match spec.loop_origin.strip_prefix("agent:") {
        Some(agent_id) => Some(std::sync::Arc::new(
            nemesis_agent::knowledge::KnowledgeHandle::new(
                nemesis_path::resolve_agent_knowledge_config_path_in_workspace(
                    &shared.workspace_dir(),
                    agent_id,
                ),
            ),
        )),
        // 项目臂（知识库项目会话支持，2026-12-01）：agent_home 在场 →
        // home 域构建器直读（记录 home_path 与 workspace 派生式同点）；
        // 缺席 = None 旧行为（镜像记录缺位降级形态）。
        None => spec.agent_home.as_ref().map(|home| {
            std::sync::Arc::new(nemesis_agent::knowledge::KnowledgeHandle::new(
                nemesis_path::knowledge_config_path_in_agent_home(home),
            ))
        }),
    };
    let (mut tool_config, spawn_slot, steer_slot, context_status_slot) =
        build_shared_tool_config(shared, &cfg, &model_name, knowledge_handle.clone());
    // present_plan 工具供给（与 loop verdict 消费槽同一句柄）。
    tool_config.plan_present = Some(project_plan_present);
    // 项目 loop 同样接 present_files——交付物桶锚本 loop
    // （chat_log deliverables 落主 workspace logs，项目会话一样有交付卡）。
    tool_config.turn_deliverables = Some(agent_loop.turn_deliverables_bucket());
    tool_config.workspace = Some(project_dir.to_string_lossy().to_string());
    // 纵深防御：围栏锚项目目录且强制 restrict=true（项目模式不跟随全局
    // restrict_to_workspace 开关——项目会话写入绝不越出项目目录）。
    // （项目 home 收编）：第二根 = 项目 agent home（
    // home 必须放行——人格/记忆/plan 产物是 Bot 域数据根）；None = 单根
    // 旧行为（记录缺位降级形态）。
    // editor 开关 × 围栏两层不认账修复（本 BUG 本体装配点）：
    // 围栏接开关闸——与 auditor 同一 EditorAccessState 的 fence_gate，
    // Full Access 开 → 界外读族放行，双开 → 界外写删族放行（判定与审批
    // 层 evaluate 同源）；security 裁剪或未装配 = None 旧行为。
    // off 档 loop 级裁决：闸随管线一起关（off 时 auditor 不在 picture）。
    #[cfg(feature = "security")]
    let editor_gate = if super::loop_security_enabled(shared) {
        shared
            .security_plugin
            .as_ref()
            .and_then(|p| p.auditor().editor_access())
            .map(|e| e.fence_gate())
    } else {
        None
    };
    #[cfg(not(feature = "security"))]
    let editor_gate = None::<std::sync::Arc<dyn Fn(&str, bool) -> bool + Send + Sync>>;
    tool_config.workspace_boundary = Some(Arc::new(nemesis_agent::loop_tools::WorkspaceBoundary {
        root: project_dir.clone(),
        restrict: true,
        extra_roots: {
            // Bot 域放行根单一真相源（agent_home / `<ws>/agents/` /
            // extra_dirs，见 [`project_fence_base_roots`]——F8 根治后与
            // executor 子进程围栏两侧同源）。
            let mut roots = project_fence_base_roots(
                agent_home.as_deref(),
                &shared.workspace_dir(),
                &spec.extra_dirs,
            );
            // 知识库配对双根放行（天工系统 v1；项目 loop 2026-12-01 项目
            // 臂起与 selfbuilt 同面接镜像 home 句柄）：构造单一真相源 =
            // shared::knowledge_fence_roots（与 gateway 侧 boundary /
            // executor 分离子进程围栏三方同源，UAT 横扫 2026-11-26 修正：
            // code_root 不放行时 overlay 本地臂 access denied；句柄缺席
            // 形态 = 自然空集零放行）。
            roots.extend(crate::agent_factory::shared::knowledge_fence_roots(
                knowledge_handle.as_ref(),
            ));
            roots
        },
        editor_gate,
        // 项目 loop 不装 goals 守卫：root=项目目录，主 ws goals/ 本就界外
        // （restrict 拒绝）；项目目录内无 goals 面。
        goals_guard: None,
        // 审计面日志树保护闸（2026-11-26）不设防：root=项目目录，项目自身
        // 的 logs/（如 node 项目运行日志）是项目内容，agent 开发期写入合法；
        // 主 ws logs/ 在项目根之外（restrict 拒绝），无需此闸兜底。
        protect_log_tree: false,
        // 实例治理配置树保护闸（BUG-20261213-049）不设防：root=项目目录，
        // 项目自身的 config/（应用配置目录）是项目内容，开发期写入合法；
        // 主 ws config/ 在项目根之外（restrict 拒绝），无需此闸兜底。
        protect_config_tree: false,
        // 会话独立配置 overlay 守卫（项目会话独立配置分层装载批 2）：
        // **必须设防**——overlay 就在围栏 extra_roots 内（agent_home 是
        // 放行第二根），无守卫 = 模型可改写自己的模型/effort/tier 覆盖
        // （自我提权闭环）。精确文件比对（写删族），兄弟文件照常放行。
        // None（记录臂缺位降级形态）= 无守卫，与旧行为同。
        protect_overlay_config: config_overlay_path.clone(),
        // 读族专属放行根（goal 系统⑤）：goal 轮注入要求 agent 每轮重读
        // 主 workspace 的 goals/{id}.goal.md（绝对路径注入）——项目 loop
        // 执行根 = 项目目录且 restrict 强制 true，不放开读族放行根则
        // 注入文案写绝对路径照样被边界拒读（44+ 轮 File not found 死
        // 循环的客户端半边根因）。放行面收窄到读族 + 精确 goals 子目录：
        // 写删族不认本根（写主 ws goals/ 仍拒——项目 loop 不装
        // goals_guard 的既有语义即「无写权限即无需守卫」）。
        // goals 裁剪组合（feature 缺位）：goal 轮不在场 = 无需放行根，
        // 空根 stub（BUG-20261215-014：未门控 crate 限定引用炸裁剪矩阵）。
        read_extra_roots: {
            #[cfg(feature = "goals")]
            {
                vec![nemesis_goals::goals_dir(&shared.workspace_dir())]
            }
            #[cfg(not(feature = "goals"))]
            {
                Vec::new()
            }
        },
    }));
    // 项目 loop 同挂钩子边界（同一 Arc 实例）。
    if let Some(ref boundary) = tool_config.workspace_boundary {
        agent_loop.set_workspace_boundary(boundary.clone());
    }
    // todowrite：bot 域会话态数据，锚主 workspace（2026-11-17 污染修复
    // ——2026-11-16 修复漏网：当时误判「合法项目根消费者」，判定视角用了
    // 路由自洽而非数据归属；删侧回收站/删除链/sweeper 早已按主 ws 寻址）。
    // 会话键在文件名里消毒隔离，同主 ws 的对话组会话互不串扰。
    tool_config.todo = Some(nemesis_agent::loop_tools::TodoToolConfig {
        workspace: shared.workspace_dir(),
        event_tx: shared.agent_event_tx.clone(),
    });
    // bot 域产物根（截图 temp / web_fetch spill）：同上数据归属视角——
    // None = 回落 workspace（主 loop 零变化），项目臂显式主 workspace。
    tool_config.bot_artifacts_root = Some(shared.workspace_dir());
    // F2 睡眠累计预算（等待事件化计划 2026-12-02；BUG-20261212-107 改
    // 显式档）：项目 loop 混载交互会话（L6++），config 契约「闸只进纯
    // worker 形态」——缺省派生不再武装（此前派生 3600s loop 终身累计把
    // 交互 sleep 截断），显式 n 才武装、显式 0 = 关。评审等待正路 =
    // board_wait 事件化阻塞；纯 worker 形态（集群 worker 臂）保持三态
    // 全量解析不变。
    if let Some(total) = cfg
        .board
        .as_ref()
        .and_then(|b| b.worker.resolved_sleep_budget_secs_explicit())
    {
        tool_config.sleep_budget = Some(nemesis_agent::loop_tools::SleepBudget::new(total));
        info!(
            project = %spec.display_name,
            "[AgentFactory] project loop sleep budget armed: {total}s total (board.worker.max_sleep_total_secs, explicit)"
        );
    }
    // 剥离：skills 不挂项目 loop（None 覆盖对 cfg 双臂类型都成立——
    // 字段在 feature 关闭时本就是 Option<>）。工具集差异 = 项目 prompt
    // 更短 + 两 loop 共有工具 schema 交集字节一致（测试钉死）。
    // BUG-20261216-002：原 2026-09-08 剥离清单把 forge 捆绑裁掉（当时
    // 理由是 R1 禁异步续行，forge 与之无关被捎带），forge 记录链
    // （tool_dispatch/llm_turn 经 loop.forge 记经验+轨迹）自此在项目
    // 会话/自建 agent 上恒断——自学习永远收不到这两类会话的料。
    // 2026-12-16 与主 loop 对齐：工具（forge_executor）+ 记录
    // （下方 set_forge）双开；skills 剥离保留（主 workspace 资产边界）。
    tool_config.skills_loader = None;
    tool_config.skills_registry = None;
    // TIANGONG 存在性声明闭包（天工系统 v1；2026-12-01 项目臂起项目
    // loop 与 selfbuilt 同面接镜像 home 句柄）：
    // 层锚定 = 各 pair code_root 侧项目层级（根 + 排序直接子目录），
    // 与 main 臂同锚（UAT 修正 2026-11-26——初版锚 exec_root 同病）。
    // 开关关 = None = 段缺席。
    if let Some(khandle) = knowledge_handle.clone() {
        let decl_handle = khandle.clone();
        agent_loop.set_knowledge_section_source(std::sync::Arc::new(move || {
            nemesis_agent::knowledge_decl_section(&decl_handle.get())
        }));
        // 指令链水合 + 触碰失效 redirect 依据（2026-12-07 发现②最小修）：
        // 项目/selfbuilt loop 与 main 臂同面注入——三件套读镜像优先、
        // 写后触碰双查。None（句柄缺席 = 镜像记录缺位降级）= 本地直读
        // 旧形态。
        agent_loop.set_knowledge_handle(Some(khandle));
    }
    // 本机开发环境工具链资源库注入（锚主 workspace 的 config.dev_env.json）：
    // 项目 AgentLoop（L6++）与自建 Agent 共享本机工具链盘点，mtime 热生效；
    // VM Guest 档由 messages.rs 的 is_vm_exec_env 守卫自动跳过。
    {
        let dev_env_handle = std::sync::Arc::new(
            nemesis_agent::dev_env::DevEnvHandle::from_workspace(&shared.workspace_dir()),
        );
        agent_loop.set_dev_env_section_source(dev_env_handle.into_section_source());
    }
    // 记忆分域：namespace 空（main/项目镜像）维持剥离——增强
    // 内存是主 workspace 资产，行为零变化；非空（自建 agent `agents/<id>`）
    // 挂本域 manager（jsonl 与向量库都落自己域），主 corpus 不可见。增强
    // 内存总开关关（shared.memory_manager=None）= 全域一致关闭，自建域
    // 不旁路。选域决策单一权威 = [`memory_manager_for_namespace`]。
    // （项目 home 收编）：项目 home 在场 = 记忆数据落
    // `<home>/memory/memory_vector`（项目记忆与会话记忆隔离），
    // 与主会话/自建域互不可见；config 仍用主 ws（既有语义）。
    // v3 批次 4（①②）：固定臂 manager 提为具名绑定——既喂工具 executor
    // 主域臂，也喂注入通道固定臂（下方注入装配）。
    #[cfg(feature = "memory")]
    let spec_memory_fixed = if let Some(ref home) = agent_home {
        memory_manager_for_data_dir(shared, &home.join("memory").join("memory_vector"))
    } else {
        memory_manager_for_namespace(shared, &spec.memory_namespace)
    };
    tool_config.memory_executor = {
        #[cfg(feature = "memory")]
        {
            // 会话资产区（2026-11-12，拍板「只在分叉时分叉」；v3 批次 4 扩面
            // 后解析臂= fork / 新建项目 / 新建 cluster worker 私有池）：项目
            // loop 同注独立域解析器——homes_root = 主 workspace（2026-11-16
            // 污染修复：项目会话 home 树统一锚主 workspace，不再落项目
            // 目录——项目目录是用户真实工作树）；解析 None 会话回落固定臂
            // spec_memory_fixed（主镜像域 / 项目 agent 域，存量行为零变化）。
            spec_memory_fixed.clone().map(|mgr| {
                let homes_root = shared.workspace_dir().to_path_buf();
                let shared_for_domains = shared.clone();
                let exec = nemesis_memory::memory_tools::MemoryToolExecutor::new(mgr)
                    .with_session_domain_resolver(Arc::new(move |session_key| {
                        let dir = nemesis_agent::session_home::resolve_session_memory_domain(
                            &homes_root,
                            session_key,
                        )?;
                        memory_manager_for_data_dir(&shared_for_domains, &dir)
                    }));
                Arc::new(exec)
            })
        }
        #[cfg(not(feature = "memory"))]
        {
            None
        }
    };
    // v3 批次 4（①②）：spec 形态 loop 注入装配（解除下方显式不装配清单中
    // 的 memory_inject 项）——固定臂 = spec_memory_fixed（项目镜像域/自建
    // 域）；解析器与主 loop 同源（build_inject_domain_resolver：fork/新建
    // 项目/新建 cluster worker 私有池）；emb.auto_inject/top_k 读同一
    // config.enhanced_memory.json（同源门控）。recall gate 随域挂由域构造
    // 单点 memory_manager_for_data_dir 覆盖（固定臂与解析臂两层都过）。
    // 注入是只读检索不落盘——项目/自建 loop 开注入不产生跨域写入面。
    #[cfg(feature = "memory")]
    {
        let config_dir = shared.workspace_dir().join("config");
        let (auto, top_k) = {
            let emb = nemesis_memory::vector::embedding_config::load_embedding_config(&config_dir);
            (emb.auto_inject, emb.auto_inject_top_k)
        };
        agent_loop.set_memory_inject(spec_memory_fixed.clone(), auto, top_k);
        agent_loop.set_memory_inject_domain_resolver(Some(build_inject_domain_resolver(shared)));
        if auto {
            info!("[AgentFactory] spec loop memory auto-inject enabled (top_k={top_k})");
        }
    }

    // executor 分离通道锚项目目录（项目会话的 exec/MOVE 工具经子进程在项目
    // cwd 执行；enabled/sandbox 开关与主 loop 同源 config）。：常驻
    // 路由按 spec 的解析闭包挂接（项目=kind+project_id 记录匹配；记录缺
    // 席时调用时诚实回落 per-call）。：围栏放行根（agent home / 会话资产
    // 区树 / extra_dirs）与 gateway 侧 boundary 同源单一真相源
    // [`project_fence_base_roots`]（F8 根治：此前本侧手拼漏 `<ws>/agents/`
    // ——项目 loop 开 executor 分离时子进程内对该树的写/exec cwd 被拒，
    // 两侧围栏不同根），透传 per-call 子进程 env 开关两侧围栏同根。
    let executor_extra_roots = project_fence_base_roots(
        agent_home.as_deref(),
        &shared.workspace_dir(),
        &spec.extra_dirs,
    );
    // 知识库双根 + 子进程重定向（天工系统 v1；2026-11-26 UAT 横扫围栏
    // 透传 + 2026-11-27 第三轮横扫重定向接线）：不再在调用侧手工拼
    // knowledge_fence_roots——句柄直传装配函数单源派生（围栏双根 +
    // knowledge_config_path env 透传，子进程四文件工具重定向真实发生）。
    // 项目 loop 2026-12-01 项目臂起句柄接镜像 home 配置（同 selfbuilt 面）；
    // 句柄缺席形态 = 空集 + env 缺席（与 gateway 侧同相）。
    // 审计面日志树保护豁免镜像（2026-11-26）：项目会话 executor 子进程
    // root=项目目录——项目自身的 logs/（如 node 项目运行日志）是项目内容，
    // agent 开发期写入合法；gateway 侧项目 boundary 同为 protect_log_tree
    // =false，两侧同相。
    // 会话独立配置 overlay 守卫镜像（分层装载批 2）：项目+executor 组合
    // 形态下 agent_home 同样在子进程围栏 extra_roots 内——overlay 守卫
    // 经 env `NEMESISBOT_PROTECT_OVERLAY_CONFIG` 透传子进程（开关两侧
    // 同根，缺 None = 记录臂降级形态无守卫与旧 spawn 字节同）。
    let executor_channel = crate::exec_world::build_executor_channel_with_extra_roots(
        &shared.home,
        &project_dir,
        shared.config_store.handle(),
        executor_extra_roots,
        false,
        knowledge_handle.as_ref(),
        config_overlay_path.clone(),
        // 读族专属放行根（goal 系统⑤镜像，2026-12-25 复审残留缺口修复）：
        // 与上方 boundary read_extra_roots 同源（主 ws goals/ 读根，goal
        // 轮注入要求 agent 重读绝对路径）——项目+executor 组合形态子进程
        // 围栏读面同根（写删族照旧不认，写面零扩大）。主 ws 形态 goals/
        // 在 root 内，两侧本就恒空。
        {
            #[cfg(feature = "goals")]
            {
                vec![nemesis_goals::goals_dir(&shared.workspace_dir())]
            }
            #[cfg(not(feature = "goals"))]
            {
                Vec::new()
            }
        },
    )?;
    let persistent_route = spec
        .persistent_resolve
        .as_ref()
        .and_then(|resolve| persistent_route_for(shared, resolve.clone()));
    register_tools_and_mcp(
        &mut agent_loop,
        shared,
        &tool_config,
        executor_channel.as_ref(),
        persistent_route.as_ref(),
    );

    // 与主 loop 同源（agent_factory 上方主装配:1142-1150 同款）：把注册期
    // 构造的 executor stash 进 loop——set_memory_approval_gate 读的就是这个
    // 槽，缺 stash = 挂闸静默 no-op（真机 E2E 撞见：项目会话
    // memory_store 零审批直写，闸调用看着在场实际空转）。
    #[cfg(feature = "memory")]
    if let Some(ref exec) = tool_config.memory_executor {
        agent_loop.set_memory_executor(exec.clone());
    }

    // memory 审批闸与主 loop 同源（真机 E2E 撞见的不对称：主
    // loop 在 runtime 装配挂 GatewayMemoryGate，项目 loop 此前从不挂——
    // 项目会话 memory_store/memory_forget 零审批直写，违背「项目会话不
    // 是安全旁路」）。
    //
    // 时序（真机日志实锤，推翻本注释初版「构建点在填槽之后」）：
    // boot 期项目 loop 由 post_agent start_all 构建（ProjectLoops starting
    // .499），而 approval_slot 在 runtime 审批装配才填（Approval manager
    // wired.669，晚约 170ms）——构建期急读必空。故挂槽版闸（from_slot）：
    // approve 时点才解析 manager，调用时槽早已填齐；槽真空（审批装配缺席）
    // = deny fail-closed（闸内 WARN 揪出），绝不静默放行。
    // BUG-20261204-046：守卫加 memory_manager（与 executor 构造同源）——
    // memory 功能关闭时 executor 合法缺席，拦下调用防 assembly-order WARN 误报。
    #[cfg(all(feature = "memory", feature = "security"))]
    if shared.security_plugin.is_some() && shared.memory_manager.is_some() {
        agent_loop.set_memory_approval_gate(Arc::new(
            crate::commands::gateway::GatewayMemoryGate::from_slot(shared.approval_slot.clone()),
        ));
    }

    // tool_policy 双闸输入（current_hidden_tools 单点合并 → 供给闸 +
    // dispatch 闸同源生效）。deny/hidden 折算保留（黑名单无增量工具问题，
    // 通配语义同 agents.hidden_tools）。（二轮复评）：allow
    // 白名单改**直挂 loop 槽**（set_tool_policy_allow）——旧「注册面 ∖ allow」
    // 折算只吃注册期快照，MCP 热加载的新工具不在快照里就漏拦（注释自认的
    // 已知边界）；双闸现读槽值后动态新工具天然落闸，折算取缔。
    {
        let hidden = spec.tool_policy_hidden.clone();
        if !hidden.is_empty() {
            agent_loop.set_extra_hidden_tools(hidden);
        }
        if !spec.tool_policy_allow.is_empty() {
            agent_loop.set_tool_policy_allow(spec.tool_policy_allow.clone());
        }
    }

    // 评审回复等待原语（等待事件化 2026-12-02）：board_wait 工具（post 发
    // 讨论评论 + wait 阻塞等回复）——本地派发 worker（项目 loop）的评审
    // 等待入口，替代「sleep 预算盲睡」节奏。self 身份 = `worker:{项目名}`
    // （wait 过滤锚：自己发的邀请评论不唤醒自己，同 kind 精确等值——用户
    // admin/评审 agent 评论正常醒）。store 未装配（board feature 裁掉）=
    // 不注册零影响；cluster worker loop（cluster.rs 形态）不装——跨节点
    // 事件传导首批不做（集群档维持既有节奏，后续接同一内核严禁两套）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    if let Some(ref board_store) = shared.board_store {
        // 落痕开关从 board.discussion.wait_trace_comment 透传（缺省 on——
        // 等待证据由基础设施落痕，boardwait 落痕计划 2026-12-03）。
        let board_wait_trace = cfg
            .board
            .as_ref()
            .map(|b| b.discussion.wait_trace_comment)
            .unwrap_or(true);
        agent_loop.register_tool(
            crate::board::wait_tool::TOOL_NAME.to_string(),
            Box::new(crate::board::wait_tool::BoardWaitTool::new_with_trace(
                board_store.clone(),
                format!("worker:{}", spec.display_name),
                board_wait_trace,
            )),
        );
        info!(
            project = %spec.display_name,
            "[AgentFactory] board_wait tool registered (project loop worker)"
        );
    }

    // Checkpoint 影子库：turn 记录 + git 影子库都落主 workspace
    // logs/project_checkpoints/{pid}/（不污染用户项目目录——项目带.git
    // 时 CheckpointStore 默认影子位置从 root 派生会落进项目目录，必须
    // new_with_shadow 显式指定；root=项目目录仅作.git 后端探测锚）。
    // （项目 home 收编）：项目 home 在场 = 影子库迁
    // `<home>/checkpoints/`（Bot 域数据根）；旧数据不迁移——存量
    // 项目 rewind/fork 回档失效（可接受）。None = 主 ws 旧路径（记录缺位
    // 降级形态连续性保留）。
    {
        let cp_dir = match agent_home.as_ref() {
            Some(home) => home.join("checkpoints"),
            None => project_checkpoint_dir(&shared.workspace_dir(), &spec.checkpoint_key),
        };
        // 懒落盘（2026-11-30）：不预建父目录——git 后端在首次 checkpoint
        // 访问时 init_shadow（mkpath 建 repo.git 全路径）；JSON 回落在首次
        // persist 时 create_dir_all。构造期零写副作用（「项目有会话之后
        // 才有资产」纪律）。
        let store = Arc::new(nemesis_agent::checkpoint::CheckpointStore::new_with_shadow(
            Some(cp_dir.clone()),
            project_dir.clone(),
            cp_dir.join("repo.git"),
        ));
        // 统一围栏批次 3：扩展根快照注入。**不取 boundary.extra_roots
        // 全量**——那里还有 agent_home / `<ws>/agents/` 等 Bot 域内部放行
        // 根（本 store 自身就在 agent_home/checkpoints/ 下：全量喂进去 =
        // 自指快照 + rewind 连坐他会话资产）。规则单一真相源 =
        // shared::checkpoint_extra_roots（用户 extra_dirs ∪ 知识库配对双
        // 根；运行中改根需 loop 重启生效，与 boundary 语义一致）。
        store.set_extra_roots(crate::agent_factory::shared::checkpoint_extra_roots(
            &spec.extra_dirs,
            knowledge_handle.as_ref(),
        ));
        agent_loop.set_checkpoint_store(store);
    }
    if let Some(ref mgr) = shared.observer_manager {
        agent_loop.set_observer_manager(mgr.clone());
    }
    if let Some(ref ds) = shared.data_store {
        agent_loop.set_data_store(ds.clone());
    }
    agent_loop.set_channel_manager(shared.enabled_channels.clone());

    // 子代理可见性：spec 形态 loop 接线 continuation manager（共享
    // 主 workspace 的 `cluster/rpc_cache/` 盘上 store）——`__BG_SPAWN__`
    // 后台子代理的续行快照/回灌从此在本 loop 闭合（快照存这里、完成消息
    // 按 parent session_key 路由回这里）。cluster_rpc 工具仍不装配（无
    // `__ASYNC__` 产生源），cluster 恢复循环对空 peer_id 快照本就跳过；
    // rpc_cache TTL 清扫仍主 loop 侧唯一持有（共享目录，不重复扫）。
    agent_loop.set_continuation_manager(Arc::new(
        nemesis_agent::ContinuationManager::with_disk_store(&shared.workspace_dir()),
    ));

    // 显式不装配（与主 loop 的差异面）：cluster_rpc 工具（无跨节点 RPC 面，
    // 续行只剩本 loop 的后台子代理形态，见上）/ forge provider 更新（forge
    // 不挂）/ workspace state manager（见上）/ spawn_daily_* 清扫任务（共享
    // 存储的清扫主 loop 侧唯一持有）。（v3 批次 4：memory_inject 已解除
    // 不装配——见上方注入装配段，域感知 + 同源门控；fork/新建项目/新建
    // cluster worker 落各自私有池，存量会话回落本 loop 固定臂，注入只读
    // 检索不产生跨域写入面。）

    info!(
        model = %model_name,
        tools = agent_loop.tool_count(),
        project = %spec.display_name,
        "[AgentFactory] project AgentLoop built"
    );

    // Arc 定型后注入子代理 spawn 闭包（Weak 防环，与主 spawn 同理）。
    let agent_loop = Arc::new(agent_loop);
    // checkpoint gc 装配（项目 loop 独立影子
    // 库 `logs/project_checkpoints/<key>/repo.git`，同默认关；Weak 防环同主
    // loop 形态）。
    {
        let gc_cfg = shared
            .config_store
            .handle()
            .read()
            .checkpoint
            .as_ref()
            .map(|c| c.gc.clone())
            .unwrap_or_default();
        if gc_cfg.enabled
            && let Some(store) = agent_loop.checkpoint_store()
        {
            let loop_weak = Arc::downgrade(&agent_loop);
            store.set_gc(
                gc_cfg,
                Arc::new(move || {
                    loop_weak
                        .upgrade()
                        .map(|l| l.undo_stack_tree_refs())
                        .unwrap_or_default()
                }),
            );
        }
    }
    // 专家面（2026-11-16 放开 v1 边界）：名册 handle + provider 解析器注入
    // spawn 闭包（与主 loop 同源同 handle；None = 无专家面，第 11 参非空
    // 诚实 Err）。reloader roots = 主 workspace（专家模型覆盖解析锚
    // config.json 所在 workspace，与上方该 loop 的 provider reloader 同构造）。
    inject_project_spawn_fn(
        &agent_loop,
        &spawn_slot,
        project_cc_bridge.clone(),
        &shared.bus,
        &spec.loop_origin,
        shared.experts.as_ref().map(|s| s.handle()),
        Arc::new(ModelProviderReloader {
            home: shared.home.clone(),
            workspace: shared.workspace_dir(),
        }),
    );
    // 子代理飞行中驾驶（项3）：项目 loop 同款 steer 闭包注入——
    // 校验链单点在 AgentLoop::steer_subagent（loop_origin 比对保证
    // 只驾驶本项目 loop 派生的子代理）。
    inject_steer_fn(&agent_loop, &steer_slot);
    // 剩余上下文只读观测（B77）：项目 loop 同款读数闭包注入——
    // 取数单一真相源在 AgentLoop::session_context_status。
    inject_context_status_fn(&agent_loop, &context_status_slot);
    // 治理补全：connector 治理面与主 loop 同源——项目/
    // selfbuilt loop 同装 MCP（enable_mcp_reload），独占接管与 connector
    // 工具必须同覆盖，否则项目会话成为独占旁路（治理资产仍锚主 workspace，
    // 见 register_connector_governance 文档）。cfg 对齐注册条件。
    #[cfg(all(feature = "security", feature = "connectors"))]
    register_connector_governance(&agent_loop, shared);
    // 会话钩子自管面：hooks 工具与主 loop 同源（写同一份 hooks.json 的
    // scope 圈定组；项目会话同样只能给自己设）。落盘即热更（桥恒在，
    // 即刻生效语义）。
    register_hooks_tool(&agent_loop, shared);
    // 目标系统 agent 工具（2026-12-10 放开项目会话）：goal 单工具三
    // action 与主 loop 同源。治理资产恒锚主 workspace（goals/{id}.goal.md
    // + config/goals.json + evals 单一真相源，与 connector 治理面同款锚定
    // ——项目会话的 goal 绑定走自己的 session_key，评估闸引擎全局订阅
    // bus outbound + AgentEvent 广播按 session_key 匹配，天然覆盖项目
    // 会话，无 per-loop 装配）。文件守卫不设防：主 ws goals/ 对项目
    // loop 文件工具本就界外（restrict 拒绝，见上方 goals_guard=None）。
    // tier 策略与主 loop 一致：不进 tier_allowed_tools（仅 big 全量档可见）。
    // cluster worker loop 仍不装（远端任务会话无 goals 语义）。
    #[cfg(feature = "goals")]
    agent_loop.register_plugin_tool(
        crate::goals::goal_tool::GOAL_TOOL_NAME.to_string(),
        std::sync::Arc::new(crate::goals::goal_tool::GoalTool::new(
            shared.workspace_dir(),
            Some(shared.home.join("config.json")),
        )),
    );
    // fs watcher 锚项目目录（外部编辑注记只看项目内变更）。
    let _ = AgentLoop::start_fs_watcher(&agent_loop, &cfg.agents.fs_watcher);
    // ASM-08：装配自检（与主/集群 loop 同一闸，=甲）。
    assert_gateway_critical_wiring(&agent_loop, shared, "项目 loop")?;
    Ok(agent_loop)
}

/// 件3 层2：审批 manager 观察接线——一次性延迟
/// 任务。网关在运行期装配（`runtime` 步骤，loop 构建之后）才把真实审批
/// manager 挂上 auditor 槽，构建时同步 get→wrap→set 必被覆写；改为后台
/// 轮询：manager 出现即包 [`nemesis_agent::cc_hooks::ObservingApprovalManager`]
/// 回写槽位。按插件实例判重保证只包一次（loop 重建/agent 重启不重复包；
/// wrapper 的 inner 是包装时的 manager，此后无人再换槽）。超时 = warn
/// fail-open（审批照常工作，只是观察不到）。无 runtime（部分测试的同步
/// 构建路径）诚实跳过。
#[cfg(feature = "security")]
pub(super) fn spawn_approval_observer_once(
    bridge: std::sync::Arc<nemesis_agent::cc_hooks::CcHookBridge>,
    plugin: std::sync::Arc<nemesis_security::pipeline::SecurityPlugin>,
) {
    // 按插件实例判重（Weak 注册表），不用进程级旗标：同一插件只 spawn
    // 一个观察任务（loop 重建路径早退）；不同插件实例（各 ACP 会话/各
    // 测试装配各自 build_security_plugin）互不干扰——旧进程级 AtomicBool
    // 会把先装配者的状态泄漏给后装配者（全量套件里 ACP 会话测试先装配
    // → 旗标置位 → 其余插件的观察任务永不接线，2026-12-02 merge 重验
    // 实录的测试顺序干扰）。Weak 持有不延长插件寿命；消亡记录清理防
    // 地址复用（ABA）误判。
    static WIRED_PLUGINS: std::sync::Mutex<
        Vec<std::sync::Weak<nemesis_security::pipeline::SecurityPlugin>>,
    > = std::sync::Mutex::new(Vec::new());
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!("[AgentFactory] approval observer skipped: no tokio runtime");
        return;
    };
    {
        let mut wired = WIRED_PLUGINS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        wired.retain(|w| w.strong_count() > 0);
        if wired
            .iter()
            .any(|w| w.as_ptr() == std::sync::Arc::as_ptr(&plugin))
        {
            return; // 该插件已有观察任务在途/已包过（loop 重建路径）。
        }
        wired.push(std::sync::Arc::downgrade(&plugin));
    }
    let weak_plugin = std::sync::Arc::downgrade(&plugin);
    handle.spawn(async move {
        // 50ms × 1200 = 60s 封顶。网关装配在启动即挂 manager，60s 绰绰有余。
        // 仅持 Weak<SecurityPlugin>：调用方停机释放插件后下一拍（≤50ms）即自然退出，
        // 既不延长插件寿命、也不遗留 60s timer 进 runtime shutdown，且不耦合全局
        // TERMINAL_CANCEL（避免与并行测试的 OnceLock 取消相互干扰）。
        for _ in 0..1200 {
            let Some(plugin) = weak_plugin.upgrade() else {
                return;
            };
            if let Some(mgr) = plugin.auditor().get_approval_manager() {
                let wrapped =
                    nemesis_agent::cc_hooks::ObservingApprovalManager::new(mgr, bridge);
                plugin
                    .auditor()
                    .set_approval_manager(std::sync::Arc::new(wrapped));
                info!(
                    "[AgentFactory] approval observer wired (Notification: security_ask/auditor)"
                );
                return;
            }
            drop(plugin);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // 放弃时撤掉判重记录：后续 loop 重建可重试（原旗标超时路径同样
        // 未置位，保持重试语义）。
        if let Ok(mut wired) = WIRED_PLUGINS.lock() {
            wired.retain(|w| w.as_ptr() != weak_plugin.as_ptr() && w.strong_count() > 0);
        }
        warn!(
            "[AgentFactory] approval observer gave up after 60s: no approval manager appeared (approval still works, just unobserved)"
        );
    });
}
