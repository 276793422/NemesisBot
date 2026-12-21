//! WebSocket API handlers for all dashboard modules.
//!
//! Each module handler implements [`ModuleHandler`](crate::ws_router:ModuleHandler)
//! and is registered via [`register_all`]. Handlers are pure business logic and
//! transport-agnostic — they read/write configuration files and workspace data.

pub mod agent;
// （devtool-upgrade）：dashboard 审批卡 WSAPI（approval.respond /
// approval.pending）。无 feature 闸——responder 槽在 nemesis-types，未装配时
// handler 诚实报「未装配」。
pub mod agents;
pub mod approval;
pub mod assets;
/// 用途登记（#1：agent_charter.json + charter.get/set + plan 建议投影）。
pub mod charter;
// 看板三模块（board.* WSAPI / U-B 本地封存数据面 / Swarm 资产下载端点）
// 随 `board` feature 进出——nemesis-board 是 optional 依赖（rusqlite bundled
// 随它退出 iotsmall 依赖图）。关 = board.* 命令从注册表面消失（诚实体裁）。
#[cfg(feature = "board")]
pub mod board;
// 交付账本 WSAPI（deliveries.list/by_run/get/confirm/
// reject/patch；bridge 未装配时诚实报错——headless/独立 web 测试形态）。
pub mod deliveries;
// Swarm：看板资产下载端点（HTTP，非 WSAPI；token 即凭据）。
#[cfg(feature = "board")]
pub mod board_asset;
pub mod channels;
pub mod chat;
#[cfg(feature = "cluster")]
pub mod cluster;
#[cfg(feature = "cluster")]
pub mod cluster_persona_gen;
pub mod prompt_ticket;
// 统一工作台 WSAPI（workbench.get / workbench.respond）：触点文档级重页
// 的取数与动作漏斗路由壳。随 `board` feature 进出（依赖 board store 与
// board::touchpoints 漏斗）。
#[cfg(feature = "board")]
pub mod workbench;
// QUIC 中继 WSAPI（与集群解耦）：quic.relay.*（服务端启停/配置/
// 状态）+ quic.registry.members（服务端全量名册）。无 feature 闸——命令面
// 恒注册（清单稳定，voice-capture/roaming 先例），feature 关 = handler
// 内诚实降级；**零 Cluster 类型依赖**（集群未编译时本模块照常工作）。
pub mod quic;
// 工具事件触发 workflow 自动化（注册表 CRUD + 进程
// 缓存 + 事件泵）。随 workflow feature 进出——引擎不在则规则永不触发，
// 诚实裁剪。
#[cfg(feature = "workflow")]
pub mod automations;
pub mod coding;
pub mod commands;
pub mod config;
// 行动代理：connector 数据面（connectors.list /
// connectors.receipts.list / paperbroker.ledger，只读——执行入口是 agent
// 的 connector_invoke 工具，走完整安全管线）。`connectors` feature 门控——
// nemesis-connectors 是 optional 依赖，被它无条件依赖的 nemesis-security
// （Ed25519 签名/信任库复用）随之进出。
#[cfg(feature = "connectors")]
pub mod connectors;
// Full Access 编辑器放行开关 WSAPI（用户裁决）——
// editor.get/set。security 闸：EditorAccessState 在 nemesis-security。
#[cfg(feature = "security")]
pub mod editor;
// canvas.close 关闭回执（打开是 SSE 单向推送，无 WSAPI 开命令）。
pub mod canvas;
// 浏览器接管管理面（browser.* WSAPI；browser feature 门控，manager 槽
// 未装配时 handler 诚实报「未装配」）。
#[cfg(feature = "browser")]
pub mod browser;
pub mod estop;
// 知识库重定向（天工系统 v1，2026-11-26）：knowledge.get/set——配置按
// 实体路由（main=workspace config / selfbuilt=agent home config / 项目
// 会话 v1 诚实报不支持）；写盘即热生效（KnowledgeHandle mtime 缓存）。
pub mod knowledge;
// 天工知识库生成面（tiangong feature 门控，2026-12-03 计划 B2）：
// tiangong.list/generate/resume/cancel/status/history 六命令——引擎住
// nemesisbot bin crate，本面走窄 trait 槽（gateway 装配注入，槽空诚实报）。
#[cfg(feature = "tiangong")]
pub mod tiangong;
// webchat 通道管理面（webchat feature 门控，M1.5 进程内通道批）：
// webchat.status/enable/disable 三命令——引擎住 nemesisbot bin crate，
// 本面走窄 trait 槽（gateway 装配注入，槽空诚实报）。
#[cfg(feature = "webchat")]
pub mod webchat;
// 事件驱动唤醒管理面（events.status/rules.get/rules.save；`events` feature
// 门控——读泵观测快照 + events.json 规则 CRUD；项1 P2）。
#[cfg(feature = "events")]
pub mod events;
// webhook 事件源 HTTP 入口（POST /api/events/webhook/{token}；`events`
// feature 门控——token 即凭据公开端点 + 泵 submitter 静态槽；2026-11-16
// 事件源扩展 P1）。
#[cfg(feature = "events")]
pub mod events_webhook;
// 自配速 durable loop 管理面（loops.* 七命令；`loop` feature 门控——
// <workspace>/loops/*.json 人控面；项5）。
#[cfg(feature = "loop")]
pub mod loops;
// 目标（goals）管理面（goals.* 八命令；`goals` feature 门控——
// <workspace>/goals/*.goal.md + config/goals.json 人控面）。
#[cfg(feature = "goals")]
pub mod goals;
// 投诉举报通道（feedback.* 六命令；`compliance` 门控，国标 6.4 批 3——
// <workspace>/feedback/ledger.json 台账 + 审计热槽 gateway 注入）。
#[cfg(feature = "compliance")]
pub mod feedback;
// 服务透明度公开页管理面（transparency.get/set；`compliance` 门控，国标
// 6.2 批 3——config.transparency.json 编辑面；公众阅读面=/api/transparency）。
#[cfg(feature = "compliance")]
pub mod transparency;
// 专家子代理管理面（experts.*）——bot 侧资源层经静态槽桥注入。
pub mod experts;
// 紫微系统管理面（ziwei.* WSAPI；ziwei feature 门控，config ziwei.enabled
// 运行闸默认关）。
#[cfg(feature = "forge")]
pub mod forge;
pub mod fs;
pub mod hooks;
pub mod identity;
pub mod logs;
#[cfg(feature = "mail")]
pub mod mail;
pub mod mcp;
#[cfg(feature = "memory")]
pub mod memory;
pub mod models;
#[cfg(feature = "ziwei")]
pub mod ziwei;
// 发件箱死信面 WSAPI（dead_list / dead_replay）。状态全
// 在磁盘，重放只需 workspace 根；feature 门随 nemesis-cluster 依赖。
#[cfg(feature = "cluster")]
pub mod outbox;
pub mod persona;
pub mod plugins;
// 原生插件 UI 直调数据面（P0.7 基建通用化；恒编译无 feature 闸——
// 通用面；插件绑定/自信任边界在模块内按认证方法拒）。
pub mod plugins_native;
// 用户习惯画像（Forge 化重构后 API 面迁 nemesis-forge::userprofile；
// 无 forge feature = 画像子系统整体裁掉，profile.* 命令消失）。
#[cfg(feature = "forge")]
pub mod profile;
// WASM 插件管理面（`plugins.wasm.*` 命令实现在此，由
// plugins 模块代理分发；宿主运行时整槽静态注入，槽空诚实报错）。
#[cfg(feature = "plugins-wasm")]
pub mod plugins_wasm;
// 项目注册表 WSAPI（projects.list/create/remove/
// rename）+ resolve_session_loop 会话归属解析。无 feature 闸——bridge 槽
// 未装配时 handler 诚实报「未装配」。
pub mod projects;
// 会话资源盘点聚合命令（session.resources；计划 2026-11-17 B2）。无
// feature 闸——registry 槽未装配时 handler 诚实报「未装配」；feature 裁剪
// 的类目在 provider 装配侧缺席（响应无该键）。
pub mod resources;
// （凭据 vault）：凭据索要卡 WSAPI（credential.respond /
// credential.pending）。无 feature 闸——responder trait 在 nemesis-types，
// broker 槽（静态注入）未装配时 handler 诚实报「not wired」。
pub mod credential;
// （devtool-upgrade）：dashboard 提问卡 WSAPI（question.respond /
// question.pending）。无 feature 闸——responder 槽在 nemesis-types，未装配时
// handler 诚实报「未装配」。
pub mod question;
// GitHub Release 资产下载管线（skins / WASM 插件开发包 devkit 下载 /
// selfupdate check 共用的单一来源）。selfupdate 的 check 是无 feature 消费点
//（check/status 全平台可用），故模块不再整体门控；zip 解包等重依赖仍留在
// 各消费方的 feature 闸内。
pub mod release_fetch;
// 版本自切换通道 WSAPI（selfupdate.check/apply/status）。无 feature 闸
// manager 槽未装配（feature 关/未启动）时 handler 诚实报「未装配」。
#[cfg(feature = "sandbox")]
pub mod sandbox;
// 系统文件管理器动作单一归宿（打开目录 / 定位选中文件 / 默认应用打开）
// ——此前 projects/skills/sandbox 各一份 + fs 侧两份私有的收编点；Windows
// 臂 = explorer spawn + AttachThreadInput 激活阶梯前台看门（设计演进与
// COM 弃用实证见 shell_open 模块头注）。
pub mod shell_open;
// 第 4 步：桌面级 VM 管理面（`vm` feature——命令族全走 VmBridge，
// feature 本体零依赖，见 handlers/vm.rs 头注）。
pub mod selfupdate;
#[cfg(feature = "vm")]
pub mod vm;
// 病毒扫描管理面（scanner feature 从 security 拆出；implies security）。
#[cfg(feature = "scanner")]
pub mod scanner;
// security handler 双闸（批 0 编译裁剪，2026-12-06）：security = 8 层
// 底座命令段（config/audit/approvals/eval_rules/level/exec_deny/overview
// 等基础设施），compliance = W1-W6 增强命令段（response/baseline/
// behavior/user_behavior/endpoint/residency/prompt_eval）。两 feature
// 任一开即注册模块，命令清单随 cfg 收缩（commands() 单一真相源分片）。
#[cfg(any(feature = "security", feature = "compliance"))]
pub mod security;
// 皮肤包管理面（设置页「皮肤」tab；list/reload/detail/set_active）。
pub mod sessions;
#[cfg(feature = "skins")]
pub mod skins;
// 签名验证启动自验状态类型（接入计划）。刻意不门控——
// 纯数据透传，AppState 字段在默认 feature 下也必须编译；WSAPI 命令本体
// 在上方的 security handler。
pub mod signature_status;
pub mod skills;
pub mod system;
pub mod tasks;
// 角色目录 WSAPI（角色目录与分档供给）：roles.list——委派卡
// 角色下拉数据源（目录全量 + tier 分档可见性，与 dispatch 闸同源裁决）。
pub mod roles;
// 子代理任务注册表 WSAPI（子代理可见性）：subagents.list/
// detail/cancel——三形态统一台账读面 + 用户面终止。
pub mod subagents;
// 子代理 WSAPI handler 测试（全局注册表纯内存态；断言按唯一 marker 过滤）。
#[cfg(test)]
mod subagents_handler_tests;
// 后台进程实时输出 WSAPI：background.list/output/kill/
// steer——B4 注册表的观察面投影（AppState 槽注入，与 agent 工具通道同一 Arc）。
pub mod background;
#[cfg(test)]
mod background_handler_tests;
// 会话资源盘点聚合命令：session.resources（2026-11-17 会话资源盘点看板
// B2）——registry 静态槽注入 + meta 投影 + 三态诚实 + PerLoop 路由。
#[cfg(test)]
mod resources_tests;
// 独立代理配置 WSAPI（代理设置三项改造）：proxy.get/save——
// `config.proxy.json`（env 段 + selfupdate 段）的读写面。无 feature 闸
// （独立文件不依赖任何子系统）。
pub mod proxy;
pub mod tools;
pub mod upload;
// Vault（凭据 vault）管理面：vault.list/set/remove/
// status。security 闸——VaultStore 在 nemesis-security（vault 模块）。
// 永不显示值：list/status 只含别名与元数据，secret 只经 set 单向写入。
#[cfg(feature = "security")]
pub mod vault;
#[cfg(feature = "voice")]
pub mod voice;
#[cfg(feature = "workflow")]
pub mod workflow;

// 覆盖率：sessions 各命令缺参 bail 臂。
// create/rename happy path 不测——chat_log::write_session_meta 走
// default_path_manager() 进程级 OnceLock 单例 home，会写真实 ~/.nemesisbot。
#[cfg(test)]
mod sessions_extra_tests;

// (, quality-hardening goal 冲刺 web): sessions
// success arms (list prefix-strip, clear/delete/export) — create/rename
// happy paths stay excluded per the note above.
#[cfg(test)]
mod sessions_s10b_tests;

// AGT 覆盖率批次：mark_delivered / create 的 binding_key
// get-or-create 全链与 plain 标题臂 / set·remove_binding / rename 带 title
// happy path（test_home::lock_home() 重定向单例 home）/ rewind_to_message
// 与 redo 的缺参 bail。
#[cfg(test)]
mod sessions_agt_tests;

// 会话分享：share_create/share_list/share_revoke 三命令
// 的 handler 层测试（存储语义在 crate::share 单元测试里）。
#[cfg(test)]
mod sessions_share_tests;

// （snooze）：snooze/unsnooze 两命令守卫与全链 + 到期唤醒
// sweeper（home 单例重定向，session_bindings::tests 同款 HomeGuard）。
#[cfg(test)]
mod sessions_snooze_tests;

// 会话回收站：delete 默认回收站形态 + hard 旧语义 +
// trash 四命令守卫与全链（home 单例重定向，production() 寻址动态落 tempdir）。
#[cfg(test)]
mod sessions_trash_tests;

// （snooze 排队 + 跨设备移动 + session PR）：import/
// changed_files 两动词 + 重放 hook（unsnooze delivered / wake 消费 /
// 无 hook 滞留保留）+ orphan 兜底四臂 + list pendingCount 投影。
#[cfg(test)]
mod sessions_l22_tests;

// BUG-20261118-168 回归：sessions.list 后端收尾排序（最近活跃优先，
// pinned 组前端继承列表原序——枚举序直传跨平台不一致）。
#[cfg(test)]
mod sessions_list_order_tests;

// （B38 会话归档筛选，2026-12-18）：sessions.list 归档投影 + 三态
// 筛选——判定纯函数边界/诚实缺省（无时间锚不归档）/ 参数解析默认
// all 与响亮拒绝 / handler hide·only·null 三态（home 单例重定向，
// sessions_list_order_tests 同款 HomeGuard；老会话手写 20 天前 jsonl）。
#[cfg(test)]
mod sessions_archive_tests;

// （2026-12-10 会话列表实时状态显示）：sessions.status 批量忙/闲
// 快照——缺参 bail / loop 缺席 false 诚实缺省 / loop 在场 busy 投影。
#[cfg(test)]
mod sessions_busy_tests;

// v3 批次 3：sessions.llm_logs 报文直读——轮清单/轮详情/封顶
// 截断/穿越拒绝/未绑定键空清单。
#[cfg(test)]
mod sessions_llm_logs_tests;

// projects WSAPI 全命令臂（含未装配诚实报错）+
// resolve_session_loop 两分支 + 项目根切换。
#[cfg(test)]
mod projects_tests;

// (, quality-hardening goal 冲刺 web): shared path/file
// utility arms (absolute/traversal rejection, canonicalize fallback, atomic
// write fallback) + ConfigHandler error arms and cors.* command behavior
// (C-1 接真：None manager 诚实报错 + 真行为全链路落盘).
#[cfg(test)]
mod config_s10b_tests;
#[cfg(test)]
mod s10b_tests;

// (, devtool-upgrade): 会话级用量 WSAPI——
// logs.session_usage / backfill_session_usage / chat.context_status。
#[cfg(test)]
mod m5_session_usage_tests;

// P2B (, 根修配套): models.health 工具健康视图——
// 阈值建议 / 窗口夹取 / 账本未装配诚实空。
#[cfg(test)]
mod models_health_tests;

// 回归钉: models.add 模型 identifier 形态校验（穿越段/
// 反斜杠/空段 loud 拒，且先于 config 触达）。
#[cfg(test)]
mod models_add_validation_tests;

// BUG-20261118-169 回归: effort_probe 非 object 时
// apply_effort_autofix 注记臂跳过（嵌套可变索引对非容器 panic）。
#[cfg(test)]
mod models_effort_autofix_tests;

// 回归钉: models.* 条目引用三层查找（entry_index_by_ref 单一真相源）——
// set_default/delete/copy/rename/test/probe_effort 收编 model 串回退匹配
//（此前各点只认 model_name 别名，传 model 串恒 not found）。
#[cfg(test)]
mod models_ref_lookup_tests;

// (, devtool-upgrade): WSAPI 命令注册表——结构不变量 +
// system.commands dispatch 链路 + wsapi-commands 文档生成 +
// 安全子集 dispatch 冒烟。
#[cfg(test)]
mod l1_tests;

// (, devtool-upgrade): chat.sync 断线补拉 dispatch 测试
// （record → sync 补拉 → 窗口/gap 语义；不依赖 AgentLoop）。
#[cfg(test)]
mod chat_sync_tests;

use std::path::PathBuf;
use std::sync::Arc;

// Registration

/// （devtool-upgrade）：WSAPI 命令注册表快照——`register_all`
/// 末尾一次性发布，`system.commands` 与文档生成读取。
///
/// 设计偏差（vs 计划原文「AppState commands_registry 字段」）：AppState
/// 字面量散布 69 个测试文件 105 处（已核实不可动），新增字段是全库
/// 爆破——OnceLock 模块级快照保有同一「单一真相源」性质（register_all
/// 是唯一写点）且零爆破半径。
static COMMANDS_REGISTRY: std::sync::OnceLock<Vec<(String, Vec<&'static str>)>> =
    std::sync::OnceLock::new();

/// 已发布的命令注册表（module → 命令清单，注册顺序）。`register_all`
/// 尚未跑过时返回空切片（headless 早期诚实空表）。
pub fn commands_registry() -> &'static [(String, Vec<&'static str>)] {
    COMMANDS_REGISTRY.get().map(|v| v.as_slice()).unwrap_or(&[])
}

/// Register all module handlers with the given router.
pub fn register_all(router: &mut crate::ws_router::WsRouter) {
    router.register(Arc::new(system::SystemHandler));
    router.register(Arc::new(estop::EstopHandler));
    // 知识库重定向管理面（天工系统 v1；无 feature 门控——nemesis-config
    // 核心类型恒编译，功能开关在配置层 fail-closed）。
    router.register(Arc::new(knowledge::KnowledgeHandler));
    // 天工知识库生成面（`tiangong` feature 门控；引擎槽 gateway 装配注入，
    // 槽空诚实报「未装配」——headless / 裁剪构建零波及）。
    #[cfg(feature = "tiangong")]
    {
        router.register(Arc::new(tiangong::TiangongHandler));
    }
    // webchat 通道管理面（`webchat` feature 门控；引擎槽 gateway 装配注入，
    // 槽空诚实报「未装配」——headless / 裁剪构建零波及）。
    #[cfg(feature = "webchat")]
    {
        router.register(Arc::new(webchat::WebchatHandler));
    }
    // 事件驱动唤醒管理面（`events` feature 门控；泵快照槽未装配诚实报）。
    #[cfg(feature = "events")]
    {
        router.register(Arc::new(events::EventsHandler));
    }
    // 自配速 durable loop 管理面（`loop` feature 门控；项5）。
    #[cfg(feature = "loop")]
    {
        router.register(Arc::new(loops::LoopsHandler));
    }
    // 目标（goals）管理面（`goals` feature 门控）。
    #[cfg(feature = "goals")]
    {
        router.register(Arc::new(goals::GoalsHandler));
    }
    // 投诉举报通道（`compliance` 门控，国标 6.4 批 3；审计热槽 gateway
    // 注入，未注入 = tracing 兜底诚实降级）。
    #[cfg(feature = "compliance")]
    {
        router.register(Arc::new(feedback::FeedbackHandler));
    }
    // 服务透明度公开页管理面（`compliance` 门控，国标 6.2 批 3）。
    #[cfg(feature = "compliance")]
    {
        router.register(Arc::new(transparency::TransparencyHandler));
    }
    // 紫微系统：ziwei.* 全量命令清单随 feature 进出。
    #[cfg(feature = "ziwei")]
    {
        router.register(Arc::new(ziwei::ZiweiHandler));
    }
    // canvas 关闭回执。
    router.register(Arc::new(canvas::CanvasHandler));
    // 版本自切换通道（check/apply/status；manager 槽未装配诚实报）。
    router.register(Arc::new(selfupdate::SelfupdateHandler));
    // 审批响应端点（dashboard 审批卡 → WebApprovalManager）。
    router.register(Arc::new(approval::ApprovalHandler));
    // 提问响应端点（dashboard 提问卡 → WebQuestionBroker）。
    router.register(Arc::new(question::QuestionHandler));
    // 会话资源盘点聚合命令（session.resources；registry 槽 gateway 注入）。
    router.register(Arc::new(resources::ResourcesHandler));
    // 凭据索要卡响应端点（dashboard 凭据卡 → WebCredentialBroker）。
    router.register(Arc::new(credential::CredentialHandler));
    // 自进化 B 线：用户习惯画像（后门动作 + 开关 + 路由/遥测面）。
    #[cfg(feature = "forge")]
    router.register(Arc::new(profile::ProfileHandler::new()));
    // 行动代理：connector 数据面（registry 状态 / 凭条流水 / 纸面账本）。
    #[cfg(feature = "connectors")]
    {
        router.register(Arc::new(connectors::ConnectorsHandler));
        router.register(Arc::new(connectors::PaperBrokerHandler));
    }
    router.register(Arc::new(chat::ChatHandler));
    router.register(Arc::new(config::ConfigHandler::new()));
    router.register(Arc::new(models::ModelsHandler::new()));
    router.register(Arc::new(channels::ChannelsHandler::new()));
    router.register(Arc::new(identity::IdentityHandler));
    router.register(Arc::new(tools::ToolsHandler));
    // 资产盘点 + AI-BOM（#11+#6–10：实时聚合视图 + 快照落盘）。
    // 资产盘点管理面（#11+#6–10 AI-BOM；inventory 实时聚合 + 快照落盘）。
    router.register(Arc::new(assets::AssetsHandler));
    // 用途登记管理面（#1：agent_charter.json；charter.get/set）。
    router.register(Arc::new(charter::CharterHandler));
    #[cfg(feature = "scanner")]
    {
        router.register(Arc::new(scanner::ScannerHandler::new()));
    }
    #[cfg(feature = "memory")]
    {
        router.register(Arc::new(memory::MemoryHandler));
    }
    router.register(Arc::new(skills::SkillsHandler::new()));
    router.register(Arc::new(mcp::McpHandler::new()));
    // security handler 双闸注册（批 0 编译裁剪）：security/compliance 任一
    // 开即注册——compliance-only 组合下命令清单只剩增强段（8 层命令诚实
    // 报 unknown command）。
    #[cfg(any(feature = "security", feature = "compliance"))]
    {
        router.register(Arc::new(security::SecurityHandler::new()));
    }
    #[cfg(feature = "security")]
    {
        // Full Access 编辑器放行开关（用户裁决）——槽未装配时
        // handler 诚实报错，注册本身无副作用。
        router.register(Arc::new(editor::EditorHandler));
        // 凭据 vault 管理面（list/set/remove/status）。
        router.register(Arc::new(vault::VaultHandler));
    }
    #[cfg(feature = "sandbox")]
    {
        router.register(Arc::new(sandbox::SandboxHandler::new()));
    }
    // 第 4 步：桌面级 VM 管理面（vm feature 零依赖——探针在 bridge 侧）。
    #[cfg(feature = "vm")]
    {
        router.register(Arc::new(vm::VmHandler));
    }
    // 浏览器接管管理面（browser.* WSAPI；manager 槽未装配诚实报）。
    #[cfg(feature = "browser")]
    {
        router.register(Arc::new(browser::BrowserHandler));
    }
    #[cfg(feature = "forge")]
    {
        router.register(Arc::new(forge::ForgeHandler::new()));
    }
    router.register(Arc::new(tasks::TasksHandler));
    // (UI entry gap): 「代码开发」页 read-only status commands
    // (LSP PATH probe + tool config sections). lsp_status/lsp_install 随 lsp
    // feature 进出（关 = unknown command 诚实报错）；config（纯 config 读写）恒在。
    router.register(Arc::new(coding::CodingHandler));
    // (UI entry gap): 设置页「Hooks」Tab — hooks.json 读写
    // (hooks.json 方言, nemesis-agent cc_hooks)。No feature gate — cc_hooks 无条件编译。
    router.register(Arc::new(hooks::HooksHandler));
    // 自定义 slash 命令表（快捷提示词发送器）— CommandsView CRUD。
    // AgentLoop 侧 mtime 热重载同一文件，无需重启。No feature gate。
    router.register(Arc::new(commands::CommandsHandler));
    // (, devtool-upgrade): 聊天 `@` 文件引用的路径补全
    // 后端（fs.complete_path）。No feature gate — 遍历只读 + 有界（deadline）。
    router.register(Arc::new(fs::FsHandler::new()));
    // 插件状态总览（只读）— PluginsView 数据源。No feature gate
    // （探测逻辑无条件编译；onnx 能力状态节内含 memory cfg 门控）。
    router.register(Arc::new(plugins::PluginsHandler));
    // WASM 插件管理面命令（`plugins.wasm.*`）同挂在上方
    // plugins 模块下（实现在 plugins_wasm.rs；无需独立注册——宿主运行时
    // 整槽静态注入，槽空诚实报错）。
    // managed-agent 看板。`board` feature 门控——
    // nemesis-board 是 optional 依赖；关 = handler 整体不注册（board.*
    // 命令从 system.commands 表面消失）。
    #[cfg(feature = "board")]
    router.register(Arc::new(board::BoardHandler));
    // 统一工作台（触点重页 /workbench/:kind/:id 的 WSAPI 面）同随 board
    // feature 进出——漏斗与取数全委托 board::touchpoints（单一真相源）。
    #[cfg(feature = "board")]
    router.register(Arc::new(workbench::WorkbenchHandler));
    #[cfg(feature = "cluster")]
    {
        router.register(Arc::new(cluster::ClusterHandler::new()));
    }
    // QUIC 中继独立 WSAPI（解耦；零 Cluster 类型依赖，恒注册）。
    router.register(Arc::new(quic::QuicHandler::new()));
    // 邮件基础设施 WSAPI（plugin_mail 宿主面；`mail` feature 门控——
    // 槽空=诚实报「插件未装载」，注册面本身随 feature 裁剪）。
    #[cfg(feature = "mail")]
    router.register(Arc::new(mail::MailHandler));
    // 插件 UI 通用服务面（P0.6；恒注册，无 feature 闸——通用面；票据/
    // list 面按认证方法在模块内再拒作用域会话）。
    router.register(Arc::new(crate::plugins_ui::PluginsUiHandler));
    // 原生插件 UI 直调数据面（P0.7；恒注册，无 feature 闸——通用面；
    // 桥槽空诚实报错，信任阶梯在 nemesisbot 侧桥）。
    router.register(Arc::new(plugins_native::PluginsNativeHandler));
    // 独立代理配置（config.proxy.json；恒注册，无 feature 闸）。
    router.register(Arc::new(proxy::ProxyHandler));
    router.register(Arc::new(logs::LogsHandler));
    router.register(Arc::new(agent::AgentHandler));
    #[cfg(feature = "voice")]
    {
        router.register(Arc::new(voice::VoiceHandler::new()));
    }
    router.register(Arc::new(persona::PersonaHandler::new()));
    router.register(Arc::new(sessions::SessionsHandler));
    // 皮肤包管理面（设置页「皮肤」tab；`skins` feature 门控，IoT 裁剪面）。
    #[cfg(feature = "skins")]
    {
        router.register(Arc::new(skins::SkinsHandler::new()));
    }
    // 发件箱死信面（列表 + 手动重放）。
    #[cfg(feature = "cluster")]
    router.register(Arc::new(outbox::OutboxHandler));
    // 项目注册表 WSAPI（bridge 未装配时诚实报错）。
    router.register(Arc::new(projects::ProjectsHandler));
    // Agent 持久实体 WSAPI（agents.list/get/create/remove；
    // bridge 未装配时诚实报错——headless/独立 web 测试形态）。
    router.register(Arc::new(agents::AgentsHandler));
    // 交付账本 WSAPI（deliveries.*；bridge 未装配时诚实
    // 报错——headless/独立 web 测试形态）。
    router.register(Arc::new(deliveries::DeliveriesHandler));
    // 角色目录（角色目录与分档供给）：roles.list。
    router.register(Arc::new(roles::RolesHandler));
    // 专家子代理管理面（experts.list/get/create/update/remove/set_enabled；
    // bot 侧 store 经静态槽桥注入——槽空诚实报错，headless/独立 web 测试态）。
    router.register(Arc::new(experts::ExpertsHandler));
    // 子代理可见性：subagents.list/detail/cancel。
    router.register(Arc::new(subagents::SubagentsHandler));
    // 后台进程实时输出（2026-11-06 P1）：background.list/output/kill/steer。
    router.register(Arc::new(background::BackgroundHandler));
    #[cfg(feature = "workflow")]
    {
        router.register(Arc::new(workflow::WorkflowHandler));
        // automations（automations.list/set/remove；注册表 CRUD +
        // 进程缓存刷新——事件泵在 gateway 侧 agent_build 装配）。
        router.register(Arc::new(automations::AutomationsHandler));
    }

    // 注册完成后发布命令注册表快照（OnceLock 首写胜出——重复注册
    // 内容一致，静默忽略后续 set 失败）。
    let _ = COMMANDS_REGISTRY.set(router.commands_registry());
}

// Shared utilities

/// Mask a sensitive string, showing only the first 4 and last 4 characters.
pub fn mask_sensitive(value: &str) -> String {
    if value.len() <= 8 {
        return "****".to_string();
    }
    // floor/ceil to char boundary — passwords may contain multibyte chars.
    let end = nemesis_types::utils::floor_char_boundary(value, 4);
    let start = nemesis_types::utils::ceil_char_boundary(value, value.len() - 4);
    format!("{}****{}", &value[..end], &value[start..])
}

/// Check whether a field name is considered sensitive and should be masked.
///
/// 全等匹配语义（非 contains）：「token」包含匹配会误伤 `tokens_used`/
/// `token_count` 之类统计字段，把 UI 数字变 `****`。复合命名的凭据字段
/// 必须逐个显式进名单（BUG-20261122-043：此前漏 `verification_token`/
/// `channel_secret`/`channel_access_token`/`encoding_aes_key`/`private_key`/
/// `imap_password`/`smtp_password` 七个——channels.config 输出把飞书验证
/// token、LINE 签名密钥/访问令牌、企业微信回调 AES key、nostr 64-hex 私钥、
/// 邮件 IMAP/SMTP 明文密码原文回传前端）。**新增字段时 mask 与 restore
/// 自动对称**：`restore_masked_named_fields` 共用本名单，不会把掩码持久化。
/// `client_key_path` 类**路径**字段刻意不进名单（路径非凭据值，mask 掉
/// 会破坏 UI 显示文件位置的能力）。
pub fn is_sensitive_field(field_name: &str) -> bool {
    matches!(
        field_name.to_lowercase().as_str(),
        "api_key"
            | "token"
            | "secret"
            | "password"
            | "auth_token"
            | "app_secret"
            | "encrypt_key"
            | "access_token"
            | "bot_token"
            | "app_token"
            | "client_secret"
            | "verification_token"
            | "channel_secret"
            | "channel_access_token"
            | "encoding_aes_key"
            | "private_key"
            | "imap_password"
            | "smtp_password"
    )
}

/// Value-side mask core produced by [`mask_sensitive`] / [`mask_secret_entry`].
const MASK_CORE: &str = "****";

fn contains_mask(s: &str) -> bool {
    s.contains(MASK_CORE)
}

/// Recursively mask known sensitive field names in a JSON value.
pub(crate) fn mask_sensitive_fields(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let new_map: serde_json::Map<String, serde_json::Value> = map
                .into_iter()
                .map(|(k, v)| {
                    if is_sensitive_field(&k)
                        && let Some(s) = v.as_str()
                        && !s.is_empty()
                    {
                        return (k, serde_json::Value::String(mask_sensitive(s)));
                    }
                    (k, mask_sensitive_fields(v))
                })
                .collect();
            serde_json::Value::Object(new_map)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(mask_sensitive_fields).collect())
        }
        other => other,
    }
}

/// Extract the key part of a `"Key: value"` / `"KEY=value"` entry.
fn entry_key(s: &str) -> &str {
    match s.find([':', '=']) {
        Some(i) => &s[..i],
        None => s,
    }
}

/// Whether an entry key (header/env name) looks credential-bearing.
fn is_sensitive_entry_key(key: &str) -> bool {
    let k = key.trim().to_lowercase();
    [
        "authorization",
        "token",
        "key",
        "secret",
        "password",
        "cookie",
        "credential",
    ]
    .iter()
    .any(|pat| k.contains(pat))
}

/// Mask the value part of a `"Key: value"` / `"KEY=value"` entry (key kept);
/// entries without a separator are masked whole. Non-sensitive keys pass
/// through untouched (e.g. `Content-Type`, `HOME`).
pub(crate) fn mask_secret_entry(s: &str) -> String {
    match s.find([':', '=']) {
        Some(i) => {
            let (key, rest) = s.split_at(i + 1);
            let value = rest.trim_start();
            if !is_sensitive_entry_key(key) || value.trim().is_empty() {
                return s.to_string();
            }
            let lead = &rest[..rest.len() - value.len()];
            format!("{key}{lead}{}", mask_sensitive(value.trim_end()))
        }
        None => {
            if is_sensitive_entry_key(s) && !s.is_empty() {
                mask_sensitive(s)
            } else {
                s.to_string()
            }
        }
    }
}

/// Restore masked entries (`"Key: ****"` form) in `incoming` from `existing`
/// by matching the key part. Unmatched masked entries are a loud error —
/// the caller must not persist a mask as a real value.
pub(crate) fn restore_masked_entries(
    incoming: &mut [String],
    existing: &[String],
) -> Result<(), String> {
    for entry in incoming.iter_mut() {
        if !contains_mask(entry) {
            continue;
        }
        let key = entry_key(entry);
        match existing
            .iter()
            .find(|e| entry_key(e) == key && !contains_mask(e))
        {
            Some(orig) => *entry = orig.clone(),
            None => {
                return Err(format!(
                    "条目 '{key}' 是掩码值且找不到原值可还原，请重新输入完整值"
                ));
            }
        }
    }
    Ok(())
}

/// 数组元素身份指纹：剥掉敏感名字段后的深拷贝——掩码还原的元素配对不能
/// 看凭据值本身（那正是要还原的东西），看其余全部字段。
/// pub(crate)：config.import 的 restore_redacted 数组臂同用（BUG-20261221-041）。
pub(crate) fn strip_sensitive_named_fields(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                if is_sensitive_field(k) {
                    continue;
                }
                out.insert(k.clone(), strip_sensitive_named_fields(val));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(strip_sensitive_named_fields).collect())
        }
        other => other.clone(),
    }
}

/// 在 `existing`（数组）里找与 `elem` 指纹（剥敏感字段后深相等）唯一相同
/// 的对象元素：唯一命中返回该元素（按身份配对）；零命中（元素同轮被编辑
/// 过）/歧义（重复指纹，如两条仅 api_key 不同的条目）返回 None（调用方
/// 回落按下标）。非对象元素（headers/env 等纯标量条目）恒 None。
/// pub(crate)：config.import 的 restore_redacted 数组臂同用（BUG-20261221-041）。
pub(crate) fn unique_fingerprint_match<'a>(
    existing: &'a serde_json::Value,
    elem: &serde_json::Value,
) -> Option<&'a serde_json::Value> {
    let arr = existing.as_array()?;
    let fp = strip_sensitive_named_fields(elem);
    if !fp.is_object() {
        return None;
    }
    let mut hit: Option<&'a serde_json::Value> = None;
    for e in arr {
        if e.is_object() && strip_sensitive_named_fields(e) == fp {
            if hit.is_some() {
                return None; // 歧义：两个候选不可裁决，回落下标
            }
            hit = Some(e);
        }
    }
    hit
}

/// Restore masked values in sensitive-named fields of `incoming` from the
/// matching field in `existing` (recursive over objects/arrays). A masked
/// value with no unmasked counterpart is a loud error — never persist a mask.
pub(crate) fn restore_masked_named_fields(
    incoming: &mut serde_json::Value,
    existing: &serde_json::Value,
) -> Result<(), String> {
    const NULL: serde_json::Value = serde_json::Value::Null;
    match incoming {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                match v {
                    serde_json::Value::String(s) if is_sensitive_field(k) && contains_mask(s) => {
                        match existing.get(k).and_then(|e| e.as_str()) {
                            Some(o) if !contains_mask(o) => *s = o.to_string(),
                            _ => {
                                return Err(format!(
                                    "字段 '{k}' 是掩码值且无原值可还原，请重新输入完整值"
                                ));
                            }
                        }
                    }
                    serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
                        let ex = existing.get(k).unwrap_or(&NULL);
                        restore_masked_named_fields(v, ex)?;
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        serde_json::Value::Array(arr) => {
            // 对象元素数组（model_list 等）按身份指纹配对而非下标
            //（BUG-20261114-007）：整档编辑器里插入/重排/删除条目会让下标
            // 错位，把 A 条目的掩码 api_key 从 B 条目的原值还原——跨条目
            // 凭据串换且静默落盘。指纹唯一命中 → 用命中元素做 existing；
            // 零命中/歧义 → 回落按下标（无重排的普通编辑保持原行为）。
            for (i, v) in arr.iter_mut().enumerate() {
                let ex: &serde_json::Value = match unique_fingerprint_match(existing, v) {
                    Some(e) => e,
                    None => existing.get(i).unwrap_or(&NULL),
                };
                restore_masked_named_fields(v, ex)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// 整档 typed save 入口的形状闸：配置文档必须是 JSON object。
///
/// serde 派生 struct 的 `Deserialize` 同时实现 `visit_map` 与 `visit_seq`——
/// 把 `[]` 喂给全字段带 default 的 struct 会走 `visit_seq` 零元素臂，得到
/// 「全字段落 default」的**合法**值（`from_value` 不报错）。不拦的话，畸形
/// 载荷会静默把整档配置重置为出厂默认还回 `saved:true`（BUG-20261120-027：
/// `config.save []` 实测清空 model_list/API key/端口）。字符串形态
/// `"{ }"` 走不了 visit_seq（诚实报错），唯独数组形态有洞——在 save 入口
/// 统一 object 闸封死。
///
/// 语义单一真相源 = [`nemesis_utils::json_shape`]（030 家族收口：
/// nemesis-config 读侧 / nemesis-agent cc_hooks 同一洞同一闸）。
pub(crate) fn require_object(data: &serde_json::Value, what: &str) -> Result<(), String> {
    nemesis_utils::json_shape::ensure_object(data, what)
}

/// Resolve a path relative to the workspace, preventing path traversal.
pub fn resolve_path(workspace: &str, relative: &str) -> Result<PathBuf, String> {
    // Reject paths that look absolute (drive letter or leading slash)
    let rel_path = PathBuf::from(relative);
    if rel_path.is_absolute() || relative.starts_with('/') || relative.starts_with('\\') {
        return Err("absolute paths not allowed".to_string());
    }

    let base = PathBuf::from(workspace);
    let resolved = base.join(relative);

    // Quick string check: resolved should start with base (catches drive-root escapes on Windows)
    let base_str = base.to_string_lossy();
    let resolved_str = resolved.to_string_lossy();
    if !resolved_str.starts_with(base_str.as_ref()) {
        return Err("path traversal denied".to_string());
    }

    // Canonicalize both paths for accurate comparison (handles.., symlinks, etc.)
    let canonical_base = base.canonicalize().unwrap_or_else(|_| base.clone());
    let canonical_resolved = match resolved.canonicalize() {
        Ok(p) => p,
        Err(_) => {
            // File doesn't exist yet — the string check above already caught most traversal
            if relative.contains("..") {
                return Err("path traversal denied".to_string());
            }
            return Ok(resolved);
        }
    };

    if !canonical_resolved.starts_with(&canonical_base) {
        return Err("path traversal denied".to_string());
    }
    Ok(resolved)
}

/// Extract a required string field from a JSON value.
pub fn get_str(data: &serde_json::Value, field: &str) -> Result<String, String> {
    data.get(field)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("missing field: {}", field))
}

/// Extract an optional string field from a JSON value.
pub fn get_opt_str(data: &serde_json::Value, field: &str) -> Option<String> {
    data.get(field)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Extract an optional bool field, loud on wrong types: key absent or null →
/// None (leave unchanged); present but not a bool → Err. Project convention
/// (cf. sandbox `set_config`): a present-but-mistyped key must fail visibly
/// instead of being silently ignored — the frontend bug surfaces in the same
/// turn rather than as "the toggle does nothing".
pub fn get_opt_bool_loud(data: &serde_json::Value, field: &str) -> Result<Option<bool>, String> {
    match data.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("field '{}' must be a bool (got {v})", field)),
    }
}

/// Same loud contract as [`get_opt_bool_loud`] for unsigned integers.
pub fn get_opt_u64_loud(data: &serde_json::Value, field: &str) -> Result<Option<u64>, String> {
    match data.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("field '{}' must be a non-negative integer (got {v})", field)),
    }
}

/// Same loud contract as [`get_opt_bool_loud`] for strings.
pub fn get_opt_str_loud(data: &serde_json::Value, field: &str) -> Result<Option<String>, String> {
    match data.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| s.to_string())
            .map(Some)
            .ok_or_else(|| format!("field '{}' must be a string (got {v})", field)),
    }
}

/// Same loud contract as [`get_opt_bool_loud`] for floats（BUG-20261209-015
/// 补齐 f64 变体：memory.config.set 的 similarity_threshold 此前无 loud
/// 读取器，键被静默丢弃）。
pub fn get_opt_f64_loud(data: &serde_json::Value, field: &str) -> Result<Option<f64>, String> {
    match data.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("field '{}' must be a number (got {v})", field)),
    }
}

/// Read a text file from the workspace.
///
/// BUG-20261119-179：走 `read_config_string` 剥前导 UTF-8 BOM——消费方
/// （identity/skills detail/tasks/tools/memory/cluster 预览）全部是用户
/// 可手工编辑文件，记事本「带 BOM 的 UTF-8」保存形态下裸读会把零宽
/// BOM 带进前端编辑器内容与回写（BOM 永不清洗）。无 BOM 文件字节不变。
pub fn read_workspace_file(workspace: &str, relative: &str) -> Result<String, String> {
    let path = resolve_path(workspace, relative)?;
    nemesis_utils::fsutil::read_config_string(&path)
        .map_err(|e| format!("failed to read {}: {}", relative, e))
}

/// Write a text file to the workspace (atomic write via tmp + rename).
pub fn write_workspace_file(workspace: &str, relative: &str, content: &str) -> Result<(), String> {
    let path = resolve_path(workspace, relative)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create dir: {}", e))?;
    }
    // 横向扫（journal 同族收口）：此前 rename 失败会回退
    // 「非原子直写覆盖目标」——fs::write 先截断后写，中途崩溃=半截文件落
    // 盘；且主要失败形态（目标被占用/只读）下直写同样失败，回退救不了场
    // 景、只留下原子性缺口。统一收口 nemesis-utils 权威原子写：
    // 唯一临时名 + sync_all + 失败清 tmp、原文件不动、错误上抛。0o644 对齐
    // 原 fs::write 默认（0666 & umask）的实际形态。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o644)
}

/// List files in a workspace directory, returning relative paths.
pub fn list_workspace_dir(workspace: &str, relative: &str) -> Result<Vec<String>, String> {
    let dir = resolve_path(workspace, relative)?;
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut entries = Vec::new();
    let read_dir = std::fs::read_dir(&dir).map_err(|e| format!("failed to read dir: {}", e))?;
    for entry in read_dir {
        let entry = entry.map_err(|e| format!("failed to read entry: {}", e))?;
        if let Some(name) = entry.file_name().to_str() {
            entries.push(name.to_string());
        }
    }
    entries.sort();
    Ok(entries)
}

/// Get workspace path from context or return error.
pub fn require_workspace(ctx: &crate::ws_router::RequestContext) -> Result<&str, String> {
    ctx.workspace
        .as_deref()
        .ok_or_else(|| "workspace not configured".to_string())
}

/// Get home directory from context or return error.
pub fn require_home(ctx: &crate::ws_router::RequestContext) -> Result<&str, String> {
    ctx.home
        .as_deref()
        .ok_or_else(|| "home not configured".to_string())
}

// Tests

#[cfg(all(test, feature = "workflow", feature = "security"))]
mod tests;

// Previously-written extra/more coverage modules were never `mod`-declared, so
// they silently did not compile or run. Wire them in here.
// （workflow 也在门控集里：测试体引用 nemesis_workflow / handlers::workflow，
// 只开 cluster 不开 workflow 编译时 —— 本地 --features cluster
// 单独验证时；nemesisbot 透传两者恒同开所以从未暴露。）
#[cfg(all(test, feature = "cluster", feature = "workflow"))]
mod cluster_extra_tests;
#[cfg(all(test, feature = "cluster"))]
mod cluster_more_tests;
// web3: cluster.rs deep coverage — runtime metrics, real TCP
// ping probes, nodes.refresh full arms, tasks log enrichment, topology real
// connections, config fallbacks, firewall AddrInUse, persona_generate/apply.
// /: chat.todo_get 读路径同构性测试。
#[cfg(test)]
mod chat_todo_tests;
// chat.set_mode / chat.get_mode（plan/build 双模式）测试。
#[cfg(test)]
mod chat_mode_tests;
// 角色目录与客户端委派：roles.list + chat.spawn 测试。
#[cfg(test)]
mod roles_spawn_tests;

// AGT 覆盖率批次：workspace 文件三件套的确定性失败臂
// （read 缺文件 / write 建目录失败）+ 原子写成功回读 + 绝对路径拒绝。
#[cfg(test)]
mod agt_tests;

#[cfg(all(test, feature = "cluster"))]
mod cluster_deep_tests;
// BUG-20261113-156：workbench 命令名形态契约（裸名 vs 全名）回归锁。
#[cfg(all(test, feature = "forge"))]
mod forge_extra_tests;
#[cfg(all(test, feature = "memory"))]
mod memory_extra_tests;
#[cfg(all(test, feature = "workflow"))]
mod persona_extra_tests;
#[cfg(all(test, feature = "workflow"))]
mod persona_more_tests;
#[cfg(all(test, feature = "scanner"))]
mod scanner_extra_tests;
#[cfg(all(test, feature = "scanner"))]
mod scanner_more_tests;
#[cfg(all(test, feature = "workflow"))]
mod skills_extra_tests;
#[cfg(all(test, feature = "workflow"))]
mod skills_more_tests;
#[cfg(all(test, feature = "board"))]
mod workbench_tests;
// 供应链工作流：skills.install 漏斗记账/gate 拒绝/
// uninstall 联动/verify 漂移检测的 WSAPI 面。
#[cfg(all(test, feature = "workflow"))]
mod skills_ws4_tests;
// 学得技能 manifest：learned_list/learned_remove
// 管理面 + manifest 成员资格护栏（registry 技能保护）。
#[cfg(all(test, feature = "workflow"))]
mod skills_learned_tests;
#[cfg(all(test, feature = "voice"))]
mod voice_extra_tests;
// 凭据回显脱敏批次（vault 方案 0.4.7 遗留收尾）：WSAPI 回显面
// 脱敏 + 保存路径防掩码回写（mcp servers/config、cluster token、channels）。
#[cfg(test)]
mod mask_roundtrip_tests;
