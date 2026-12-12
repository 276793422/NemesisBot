//! NemesisBot CLI entry point.
//!
//! Routes all commands to their respective handler modules.

// 双击直启 = 正式桌面应用语义（BUG：双击 bot 后弹出的
// Dashboard 附带控制台黑窗）。release 构建用 windows 子系统——系统不再
// 为进程分配控制台，双击直启只有托盘 + Dashboard。debug 构建保留 console：
// 真机测试范式（`target/debug/nemesisbot.exe gateway > console.log` 重定向、
// 交互调试）全依赖它，不得动。仅 Windows 生效，其它平台不触碰该属性。
// 连带纪律：windows 子系统进程的 console 子进程会各自弹新控制台——生产
// 路径 spawn 一律 CREATE_NO_WINDOW（remote_executor_tool.rs / background_registry.rs
// 等既有先例，手动 CLI 命令交互场景除外）。
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

/// （devtool-upgrade）：ACP agent 侧 server——编辑器等 ACP 客户端经
/// stdio JSON-RPC 接入；安全 8 层与 gateway 同源生效（详见模块头）。
mod acp;
mod adapters;
mod agent_factory;
/// Agent 持久实体管理器——两阶段创建 / main 幂等 seed /
/// 启动 sweep 收敛 / 项目镜像。记录以 tasks.db agents 表为准；home/
/// 记忆布局权威定义 = nemesis-path。无 feature 门（对话组身份是核心
/// 基础设施）；gateway boot 装配（post_agent seed 块）+ 进程槽供 WSAPI /
/// 集群宣告消费。
mod agents;
/// 看板项目档案 goal （master 侧）：执行档案落地回灌 + 超限出卡
/// （TransferSink on_landed/on_overlimit 回调入口）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_archive_ingest;
/// Swarm 资产 RPC 兜底通路（提供方侧）：asset.meta /
/// asset.chunk 两命令——跨网段 HTTP 不可达时消费方经集群 RPC 分块拉取。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_asset_rpc;
/// Swarm （资产拉取/发布执行者）：board_asset 工具（仅注册进 cluster
/// agent；自包含——只需 workspace 路径，fetch 纯 HTTP+sha256，publish 自开
/// store + 幂等密钥 + 读 gateway 落盘的 node url）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_asset_tool;
/// Swarm：master 侧 nb_bus 装配（board 信封协议 gateway glue；
/// 幂等/额度/裁决器/wake 下行/主持人裁决）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_bus;
/// 集群任务认领：board_claim 工具（仅注册进 cluster
/// agent；browse/claim 两臂，信封构造本地、RPC 复用 cluster_agent 共用件）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_claim_tool;
/// Swarm （主动发言通道）：board_discuss 工具（仅注册进 cluster
/// agent；信封/RPC 复用 cluster_agent 共用件）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_discuss_tool;
// 同因失败签名熔断账本已移 nemesis-board 公开（D：nemesis-web 手动
// 重派清账与评审链共用同一 JSON，nemesis_board::fail_streak 消费）。
/// 审批卡 diff 预览生成（挂起点把「将要发生的变化」算
/// 成 unified diff / 命令现场）。同 web_approval 门（唯一消费方）。
#[cfg(feature = "security")]
mod approval_preview;
/// 评审取证自取（evidence-on-demand）：board_evidence_read 工具（仅注册进
/// 主 agent——评审链 EvidenceOnly/ReadOnly 白名单消费；档案根围栏只读）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_evidence_tool;
/// 看板标准有效性闸批 1：宿主执行环境探测（OnceLock 一次探测 + config
/// 现读开关）——planner/replan/派发/worker/评审全链路注入的单一事实源。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_host_env;
/// 全自动流转：board_issue 工具（仅注册进主 agent——「对 master 说
/// 一句话建单」入口；create 复用 WSAPI issue.create 解析，plan 复用
/// execute_plan_chain 四入口统一定义）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_issue_tool;
/// 看板拆解链效果面（混源计划 B2.3 ④-d 自 web plan.rs 迁入：planner/AC
/// 起草/规格蒸馏 LLM 调用 + 覆盖模型解析 + 编排主体 execute_plan_chain +
/// spawn/恢复/续拆包装 + autopilot auto_plan 发车）。web WSAPI 臂经
/// effect_seams 三槽回调本模块（gateway 装配期安装）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_plan_effect;
/// 重规划器编排（四类触发点挂接 + LLM 起草 + assisted
/// 审批/autonomous 策略闸执行；建议≠授权；纯逻辑层在 nemesis_board::replan）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_replan;
/// Swarm：验收 agent 编排（in_review 批作业三态处置；触发挂
/// write_back in_review 路径，评审 LLM 走主 loop 后置装配桥）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_review;
/// 集群专业职能框架：验收链图像工件取回 + vision 评审（从交付/线程
/// 评论提取图像引用束 → 程序化取回 → base64 image part 进评审裸调用；
/// provider 走 default_slot 与主 loop 同源，降级按次回落文本评审）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_review_assets;
/// U-B（无人值守）：LLM 端点不可用恢复探针——封存期最小
/// completion 探测（TCP 通 ≠ LLM 活），解封边沿读中断档案逐单续做
/// （review→复评 / plan→续拆 / project→收口复评）；estop 优先级更高；
/// 数据面/闸在 nemesis-web board_unavailable（同源）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_unavailable;
/// 评审回复等待原语（等待事件化 2026-12-02）：board_wait 工具——本地
/// 派发 worker 的讨论发帖（post）+ 阻塞等回复（wait，事件唤醒 + 轮询
/// 兜底 + 预算超时诚实）。注册面：主 loop + 项目 loop（cluster worker
/// 不装——跨节点事件传导首批不做，内核单点 nemesis_board::wait）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod board_wait_tool;
/// 反向桥客户端（goal：节点显示名 + 反向桥与多设备汇聚，一期）：
/// 出站连远端中继、hello 握手、退避重连、conn 泵（本机 web server 字节流
/// 搬运）、access_check 比对。旁路——任何失败不影响本机 dashboard。
mod bridge_client;
/// 桥集群身份注册（goal 二期，hub 侧）：桥 hello 集群身份事件 →
/// registry 同权注册 / Offline（依赖 nemesis_cluster，随 feature 门控）。
/// `--relay` 纯中继不注入（只转发不注册边界不动）。
#[cfg(feature = "cluster")]
mod bridge_cluster;
#[cfg(feature = "cluster")]
mod bridge_rpc;
/// browser 工具（VM 档 guest 内 headless chromium 的宿主侧入口；
/// 仅 VM 档诚实执行，注册闸 = persistent 路由在场）。
mod browser_tool;
/// 通用原生插件工具桥（Native Plugin ABI 工具面 → agent `Tool` trait）：
/// 声明工具逐个成桥（`<前缀>_<裸名>`）+ 三伴生 job 工具（async 面才注册）
/// + 出站凭据复扫 + spawn_blocking/catch_unwind/墙钟帽 FFI 纪律。随
/// `security` feature（安全 8 层是 agent 工具执行的前置闸——无安全层构建
/// 不装配插件工具面，生命周期装载照常）。
#[cfg(feature = "security")]
mod cabi_tool_bridge;
#[cfg(feature = "cluster")]
mod cluster_agent;
#[cfg(feature = "cluster")]
mod cluster_request_logger_observer;
#[cfg(feature = "cluster")]
mod cluster_service;
mod commands;
mod common;
/// 看板项目档案 goal：冲突硬解执行体（auto 档——AI 硬解→机械失败
/// 重派原 worker→离线三轮接触→换人；budget 保险丝打满回落 human 档）。
#[cfg(all(feature = "board", feature = "cluster"))]
mod conflict_resolver;
/// 行动代理：connector_find / connector_invoke 动态工具
/// 对——注册表发现 + 按 connector.toml 声明执行（op_override 投影风险、
/// 统一回执、预算护栏、三绑定 http/tool/action）。模块本体零 security
/// 依赖（SecurityPlugin 槽位 cfg 内联，security 关 = None = 无闸直连），
/// 可独立编译——`connector demo` 在无 security 构建下照常四幕（幕 1 诚实
/// 跳过语义）；**agent 工具供给**的 security 闸在 agent_factory 注册点
/// （无 security 组合无 connector 工具供给面）。`connectors` feature 门控
/// ——nemesis-connectors 整包随它进出（连带 nemesis-security）。
#[cfg(feature = "connectors")]
mod connector_tools;
/// 5.3b 常态化内容安全巡检（批 5 2026-12-06）：gateway 装配期 spawn 周期
/// 任务——内置题库（content_safety::bank）逐题喂出站审查漏斗（直调
/// `review_outbound_with`，不经 agent 侧包装、不推进惩戒台账/审计链），
/// 逐域命中面统计落 `logs/content_safety_patrol/` 台账。排程间隔
/// `content_safety.patrol_interval_secs`（缺省 86400，0=关）。security ×
/// compliance 双闸（批 0 编译裁剪）：消费 SecurityPlugin（security）+
/// content_safety 漏斗（compliance）。
#[cfg(all(feature = "security", feature = "compliance"))]
mod content_safety_patrol;
/// （凭据 vault）：凭据索要卡 broker——值不 transit 通道。
/// 门控随 vault_runtime（security feature off = 无 vault 可落，卡片无意义；
/// 触发点槽空走原错误路径零回归）。
#[cfg(feature = "security")]
mod credential_broker;
/// （持久 Agent 实体）：worker 侧交付分支捕获——
/// 仅 cluster 形态消费（execute_new_task/resume_task 成功收口）。
#[cfg(feature = "cluster")]
mod delivery_gate;
/// 交付面卫生闸（BUG 2026-12-01 #3）：本地派发捕获前把基线以来变更面中
/// 的 bot 运行状态特征件 quarantine-move 出交付树（机器兜底臂；消费点在
/// local_dispatch::capture_delivery）。扫描面 = 基线以来 git diff
///（checkpoint-git 门，BUG-20261202-019 矩阵 minimal-iot 实录：git2 裸引
/// E0433）——关 = 变更面不存在，卫生闸诚实缺席，捕获主链路零变化。
#[cfg(feature = "checkpoint-git")]
mod delivery_hygiene;
/// A 端交付账本 web 面（deliveries bridge 实现）——
/// 以 tasks.db deliveries 表为准，无 feature 依赖，裁剪形态下查空账本诚实
/// 可用（写入面只在 cluster 回调/评审里产生）。
mod delivery_ledger;
mod embedded;
/// 跨进程 estop 跟随器：独立装配入口（mcp-serve / acp）镜像 gateway 的
/// 急停态（/api/internal estop_status 轮询，gateway 唯一权威源）——堵住
/// 「gateway 急停对独立进程不可达」的安全旁路缺口。
mod estop_follower;
/// eval 结果评估器（规则驱动三分类；纯函数读报告，无 Windows API——
/// rules 管理命令在所有平台可用）。
#[cfg(feature = "eval")]
mod eval_assessor;
/// 自动加固（安全图谱）：eval 风险结论 → LLM 加固建议生成/落盘/
/// 人工确认写回。模块本体纯逻辑跨平台（apply 是纯文件操作），生成侧
/// 只被 Windows-only 的 eval 评估链调用。eval × compliance 双闸（批 0
/// 编译裁剪 2026-12-06）：W5 合规增强包射程——eval-only 组合下整模块缺席。
#[cfg(all(feature = "eval", feature = "compliance"))]
mod eval_hardening;
#[cfg(feature = "eval")]
mod eval_worker;
/// broadcast 事件收尾排干（Lagged 穿透）—— NDJSON 与 ACP update
/// 泵共用的统一定义。
mod event_drain;
/// 事件驱动唤醒规则——`events` 单工具四 action：add/delete/list/history
/// （2026-12-09 会话自管工具族批 B；结构自会话——schema 无 session_key
/// 入参，宿主覆写；kind 白名单 fs/webhook/proc；delete 创建者二分只删
/// 自建；estop 冻结增删；history 回查批 C 记录账本）。
#[cfg(feature = "events")]
mod events_tool;
mod exec_worker;
/// 统一执行世界：executor 通道装配统一定义 + workflow 引擎的
/// ExecutionWorld 桥（world 部分 `sandbox` feature 门控）。
mod exec_world;
/// 专家管理面 WSAPI 桥——ExpertsStore 到 nemesis-web ExpertsBridge trait
/// 的适配（ExpertFull → JSON 投影）；gateway 启动注入静态槽。
mod experts_bridge;
#[cfg(test)]
mod experts_bridge_tests;
/// 专家子代理资源层（experts）——workspace/experts/ 目录即注册表：
/// 每专家一个目录（EXPERT.md = TOML frontmatter + 系统提示词全文）+
/// 默认子代理改名元数据。scan-on-read 单一真相源；spawn 工具与
/// spawn 闭包经同一 ExpertsHandle 注入消费。
mod experts_store;
/// 插件流程扩展：宿主侧 flow 引擎——面板插件 `[[flow.template]]` 剧本
/// 的推进者（六类 step 原语绑定既有件：connector 取数 / board 落单 /
/// agent_fixloop / 回归验收 / publish 发布 / dossier 报告；磁盘实例账本 +
/// `flow://` 代答面 + manual gate 卡点 + estop 冻结）。门控 =
/// plugins-wasm（manifest [[flow]] 段来源 + 代答桥；该 feature 已蕴含
/// security）+ board（BoardStore/TaskOrigin）+ connectors（connector 执行
/// 通路）——与 publish 消费点同闸。
#[cfg(all(feature = "plugins-wasm", feature = "board", feature = "connectors"))]
mod flow_engine;
/// flow 原语层（R8 复评整改）：flow 引擎与 publish 骨架共同消费的纯原语
/// （token 渲染 / 外链闸 / 比较式 / JSON path / plugin 出参四态）——零
/// WASM 依赖，门控取两消费方公共交集（board+connectors），publish 在无
/// WASM 裁剪组合下可编译。见 [`crate::flow_proto`] 模块文档。
#[cfg(all(feature = "board", feature = "connectors"))]
mod flow_proto;
/// Forge A 线行为回归执行器（SkillTestRunner 实现 + C 线重放执行面，feature=forge）。
#[cfg(feature = "forge")]
mod forge_test_runner;
/// 同工作区 gateway 单实例闸（BUG-20261126-123）：`.gateway.lock` 抢建 +
/// 持有者 pid + 句柄存活到进程退出；防端口走查副作用下的静默双 gateway。
mod gateway_lock;
/// 目标系统 agent 工具面（feature=`goals`）：`goal` 单工具三 action
/// （add/delete/disable）——防自锁（无 enable/done，完成只归评估闸），
/// 人建目标 delete 恒拒、disable 受 `goals.allow_agent_disable` 开关。
#[cfg(feature = "goals")]
mod goal_tool;
/// 目标系统评估闸驱动器（feature=`goals`）：bus outbound 订阅触发 turn
/// 末评估（LLM 独立评审 goal.md → DONE 落状态 / CONTINUE 注入 goal 轮）
/// + 文件保护闭包供给面（workspace_goals_guard）。裁决逻辑单一真相源在
/// nemesis-goals crate；本模块只管 IO/LLM/注入。`workspace_goals_guard`
/// 非 goals feature 构建恒 None（文件保护不设防——feature 裁剪形态）。
mod goals_engine;
/// 会话钩子自管面（HOOK 会话圈定批次三；统一存储重构后写 hooks.json 的
/// scope 圈定组）：`hooks` 工具——单工具多 action（add/delete/list），只能
/// 给自己（当前会话）设，schema 无 session 参数；RMW API 原子落盘，桥内容
/// 比对热更。仅主 gateway loop 注册（集群/headless 不装）。
mod hooks_tool;
/// 浏览器接管框架（2026-11-15）：host_browser 工具——bot 在用户机器
/// 浏览器（真 Edge/Chrome 窗口）里看页面 + 操作页面的 agent 消费点。
/// 九动作 + run_script 编排；凭据守卫三条件（域名绑定/密码框校验/
/// 防伪造）；run_script 每步过安全闸 + estop 步边界。注册闸 =
/// browser feature × BrowserManager 在场（诚实缺省）。
#[cfg(feature = "browser")]
mod host_browser_tool;
/// 集群专业职能框架：generate_image 工具（images-openai lane 唯一消费
/// 点；prompt→b64→落盘 workspace/images/，路径 sanitization 钉死输出根）。
mod image_gen_tool;
/// target="self" 单机本地执行器（网关装配面）：看板派发 target="self" 上
/// 总线直驱本机 AgentLoop，回复捕获→写回→评审触发镜像集群回调 Route 0。
#[cfg(all(feature = "board", feature = "cluster"))]
mod local_dispatch;
/// logs 五族统一 TTL 清扫器——session_logs
/// / boundary / request_logs / terminal / event_ledger 按 `config.logs.ttl`
/// 逐族保留天数清扫（0=族关），启动扫一次 + 每 6h 一拍，每族每拍限量。
mod logs_sweeper;
/// 自配速 durable loop（项5）：`loops` 单工具六 action——create/wakeup/
/// status/pause/finish/delete（绑定活跃 loop 的会话专属；按 session_key
/// 反查绑定，未绑定诚实报；delete 创建者二分——只删自建）。
#[cfg(feature = "loop")]
mod loops_tool;
/// stdio MCP server——NemesisBot 能力经 MCP 协议
/// 暴露给 Claude Code / Cursor 等客户端；式装配与 gateway 同源
/// （安全 8 层全量生效，MCP 出口不是安全旁路）。
mod mcp_serve;
/// 记忆投毒隔离的内容闸桥（批三）：注入检测 + eval 规则双信号
/// 扫描，挂 `MemoryManager::set_content_gate`——可疑记忆入库隔离留取证。
#[cfg(all(feature = "memory", feature = "security"))]
mod memory_content_gate;
/// 原生插件宿主 LLM 面（HostServices v3 `llm_complete` 真实调用器 + estop
/// 闸 + usage 记账键 `plugin:<名>/llm`；judge/small 双 lane 回落链）——
/// gateway 装配期 [`native_llm_bridge::install`] 一次注入。不依赖 security
/// feature（工具桥才依赖——LLM 面与安全 8 层无交集）。
mod native_llm_bridge;
/// 原生插件事件文件桥（通用面，宿主零插件专属代码）：任何已装载原生插件
/// 在其数据目录（根或一级子目录）写 `events.jsonl` 即被桥接——std 线程 2s
/// 轮询 tail（字节偏移游标：文件收缩/消失重置，轮转语义安全；启动只 tail
/// 新行不回放），逐行转发插件独立 EventHub + tracing（失败类 WARN，经 SSE
/// 日志桥进宿主 Logs 面）。
mod native_plugin_event_bridge;
/// 通用原生插件装载器（Native Plugin ABI，`np_` 符号族——C-ABI 解冻第五例）：
/// 参数化装载 mechanics（dlopen→双向 ABI 闸→符号解析→init→start→工具清单
/// →注册表）+ estop watch 桥（通知即移交责任）+ 多插件注册表。policy
///（开关/签名）复用统一闸 [`crate::native_plugins`]——本模块只管 mechanics，
/// 通用契约消费轮各插件臂同款调用。
mod native_plugin_loader;
/// 原生插件装载闸 + 签名策略（四个本地 C-ABI 插件 DLL 的统一裁决点）：
/// 开关文件 `<workspace>/config/plugins_native.json`（nemesis-config
/// plugins_native）+ 与 exe 自验同源的三态签名矩阵（enforce=拒载 /
/// warn=放行示警 / dormant=放行不验）+ Dashboard 本地插件库清单
///（status_list / scan_unrecognized）。
mod native_plugins;
/// 原生插件 UI 直调数据面桥（P0.7 基建通用化 Batch 1）：信任阶梯裁决 +
/// `ui_tool_scope` 作用域预筛 + dispatch 瀑布路由（ui-direct 通道）+ 信任
/// 管理面（CRITICAL 审批卡 + 审计链）。恒编译（dispatcher 无 feature 闸；
/// trust manager 依赖 security），gateway 装配期注入 nemesis-web
/// plugins.native 槽。
mod native_ui_bridge;
/// 项 C：出站通知记账 + 失败重试 sweeper——notify_state
/// 三段推进（pending→channel_accepted→confirmed）与 notify_outbox 重投。
mod notify;
/// agent 自举插件（项6）：plugin_search / plugin_propose 两工具 +
/// SelfBootstrapApprover（auto_approve 资格裁决）+ 源清单/策略/配额。
/// 依赖 plugin_bridge 的 LateInstallApprover 与 web 侧 enable_with_face_sync
///（热装 ToolSync），随 `plugins-wasm` 同闸。
#[cfg(feature = "plugins-wasm")]
mod plugin_bootstrap;
#[cfg(all(test, feature = "plugins-wasm"))]
mod plugin_bootstrap_tests;
/// WASM 插件框架 ↔ gateway 桥：agent 工具桥 / 宿主调用面 / vault
/// 凭据解析 / 安装审批晚绑 / estop 联动。随 `plugins-wasm` feature 门控
/// （该 feature implies security——信任/审计/扫描机制依赖 nemesis-security）。
#[cfg(feature = "plugins-wasm")]
mod plugin_bridge;
/// 用户习惯画像周期任务（自进化升级 B 线）。唯一消费者 = agent_factory
/// 的 forge 闸装配块（反思通道依赖 nemesis-forge）——随 forge feature
/// 同闸，无 forge 构建整模块缺席。
#[cfg(feature = "forge")]
mod profile_service;
/// 项目注册表（config/projects.json）+ 项目常驻
/// AgentLoop 管理（对话/项目双分组；注册不拥有——删项目只解除分组）。
/// 中间态：registry API 尚无二进制消费方（manager / WSAPI 接线），
/// allow 随接线移除。
#[allow(dead_code)]
mod projects;
/// 外循环（交付发布 + unknown 对账）：交付分支推远端 +
/// 外部引用创建（协议由 flow 模板 PublishProtocol 声明，域剥离-02）
/// + 三分支状态机。门控与消费点同闸（board+security+connectors）——
/// 发布需要 connector 通路、vault 凭据、board 副本。
#[cfg(all(feature = "board", feature = "security", feature = "connectors"))]
mod publish;
/// （devtool-upgrade）：Dashboard 结构化提问 broker——question
/// 工具的阻塞端 + WSAPI question.respond/pending 端（同审批 broker 形态）。
mod question_broker;
/// 项2 P2 召回质量闸 gateway 侧装配（memory.recall_gate → 小模型判定
/// 通道 → RecallGate）。消费点 = agent_factory set_memory_inject 块；
/// 无 memory feature 时模块空置（装配块不编译）。
#[cfg(feature = "memory")]
mod recall_gate;
#[cfg(all(test, feature = "memory"))]
mod recall_gate_tests;
/// d：评审结论 → 交付账本闭环——record_auto_decide 漏斗
/// 尾同步落 deliveries `review` 行 + auto_accept/redispatch 分支裁决 +
/// 项目档案自动导出 `dossier` 行。
#[cfg(all(feature = "board", feature = "cluster"))]
mod review_ledger;
/// （引入）：安全校准——规则层 × guardian LLM
/// 二审一致性标定（`security calibrate`；样本永不执行、报告不改配置）。
/// 消费 nemesis-security 的 pipeline/guardian（security feature 门控面），
/// 与 commands::security 同闸。
#[cfg(feature = "security")]
mod security_calibrate;
/// 处置联动执行器（批一）：#53 安全事件流 pre-rule tap 消费面——
/// 窗口阈值判定 + 四动作（看板评论/worker 暂停派发/自动禁插件/自动禁
/// 技能）+ 审计留痕 + 集群 pause/resume RPC handler 构造。缺省全关。
/// security × compliance 双闸（批 0 编译裁剪 2026-12-06）：消费
/// SecurityPlugin（security）+ alert/baseline/behavior 增强面（compliance）。
#[cfg(all(feature = "security", feature = "compliance"))]
mod security_response;
/// SecurityPlugin 构造统一定义（gateway /
/// headless `run` 共用，安全 9 层在无端口形态不降级）。
mod security_setup;
/// selfupdate 工具面：selfupdate_check（只读）/ selfupdate_apply（提案，
/// 人类闸=编排内 CRITICAL 审批卡）。主 loop 专属注册，编译闸=selfupdate。
#[cfg(feature = "selfupdate")]
mod selfupdate_tool;
/// 残留会话组归档提示 sweep——灰组（项目已移除）/ inactive 组
/// （注册表在、项目目录消失）纯扫描 + 报告（logs/maintenance/
/// session-groups.json），零删除（会话是用户数据），启动扫一次 + 每 6h 一拍。
mod session_group_sweeper;
/// 会话执行统计聚合器（事件泵 + loop sink + 读侧）。
mod session_stats;
/// 静态加密（批二）装配点：`security.storage_encryption` 配置 →
/// DEK provision（vault:storage/<component>）+ provider 注册。security ×
/// compliance 双闸（批 0 编译裁剪 2026-12-06）：vault 宿主（security）+
/// nemesis-utils::storage_enc 真实现（compliance；utils 侧裁剪态以 no-op
/// stub 顶替，明文照旧）。
#[cfg(all(feature = "security", feature = "compliance"))]
mod storage_enc_setup;
/// （devtool-upgrade）：Dashboard 审批管理器——auditor 的
/// require_approval 走 dashboard 审批卡（AgentEvent 广播 + WSAPI respond）。
/// 太微子系统 FFI 桥接层（2026-11-13 静态直链形态）：nemesis-taiwei 不再
/// 是 cargo 依赖——build.rs 探测 slots/taiwei/impl 静态库在场才链接并点亮
/// nb_taiwei。库缺席（开源构建）= 本模块不编译，taiwei 子命令不存在。
#[cfg(nb_taiwei)]
mod taiwei_bridge;
/// 天工知识库引擎（feature=`tiangong`，2026-12-03 计划）：三阶段流水线
/// （盘点→逐文件摘要→分层综合）程序主导生成知识库。磁盘=真相（meta 全
/// 落盘，重启即恢复）、gate=manual（用户点击=授权）、estop 冻结。裁决
/// 纯函数（ignore/白名单/伴生映射/状态机）与本模块同文件单测。
#[cfg(feature = "tiangong")]
mod tiangong_engine;
/// 天工 gateway 装配桥（feature=`tiangong`，2026-12-03 计划 B2）：LLM
/// 调用器（动态 loop 槽 + estop）+ WSAPI 面适配器（窄 trait 槽）+ SSE
/// 泵 + post_agent 装配入口。
#[cfg(feature = "tiangong")]
mod tiangong_gateway;
/// 无人值守自动放行守卫（BUG 2026-12-03 无人值守看板worker会话不自动挂审批
/// 放行）：三处无人值守执行窗（本地派发 detached / 集群 B 端 / 主端评审
/// 取证）给任务会话挂「会话级全部放行」内存态，任务窗 RAII 摘除。消费方
/// 全在 cluster 面（local_dispatch / cluster_agent / board_review），
/// 类型面随 nemesis-security——双门同闭。
#[cfg(all(feature = "cluster", feature = "security"))]
mod unattended_approval;
/// vault（计划）：进程级 `vault:<alias>` 解析器注入。
/// 门控随 nemesis-security（security feature off 时 `vault:` 引用诚实报
/// "解析器未安装"，明文/env/yaml 链路不受影响）。
#[cfg(feature = "security")]
mod vault_runtime;
/// 签名验证三态裁决：resolve_mode 统一定义
/// + 启动自验单一入口（Cli::parse 后调，enforce 失败 exit 86）+ StartCheck
/// 快照（gateway 审计链 / WSAPI status / 前端徽标数据源）。
mod verify_policy;
/// 门控随消费方：唯一生产调用点在 gateway 的 security cfg 装配块内，
/// feature off 时整块消失，本模块必须同门（no-default-features 编译）。
#[cfg(feature = "security")]
mod web_approval;
/// 紫微系统.2：profile.tools[] → AgentLoop 动态工具桥（依赖方向所限
/// ——nemesis-ziwei 不依赖 nemesis-agent，桥住本 crate；min_tier=normal +
/// ziwei 操作投影 + confirm 强审批）。
#[cfg(feature = "ziwei")]
mod ziwei_tools;

/// (b)（devtool-upgrade）：IM 通道审批卡管理器 + 组合分流。
/// web_approval 同门（依赖 nemesis_security::auditor trait）。
#[cfg(feature = "security")]
mod channel_approval;

/// （集群无人值守硬化）：跨节点批复桥 worker 侧（ask 上行
/// 登记/摘除上行 + Dashboard responder 装饰器）。双门：消费方全在
/// gateway 的 security cfg 装配块（web_mgr 在手处）+ 依赖 cluster。
#[cfg(all(feature = "cluster", feature = "security"))]
mod remote_approval;

/// （VM 项目工作副本）：gateway 同步引擎——宿主项目目录 ↔ VM
/// /workspace 的工作树对齐（开工全量 + 基线账本 + 排除规则/路径翻译
/// 单点）。消费方 = 项目路由开工闸（projects manager）+ WSAPI/CLI
/// 强制重扫。
#[cfg(feature = "vm")]
mod vm_sync;

/// ④：plugin-vm 宿主装载器（vm-display feature 门控，implies vm
/// ——display_port_query 数据源是 VmSupervisor）。
#[cfg(feature = "vm-display")]
mod vm_display_loader;

/// plugin-vm 库文件查找 + v4 签名闸（vm feature 门控）——装载臂
/// （vm_display_loader）与资源释放臂（vm_resources）的统一定义。
#[cfg(feature = "vm")]
mod vm_plugin_lib;

/// plugin-vm 内嵌资源释放臂（vm feature 门控）：dlopen 取内嵌资源
/// （镜像构建脚本 + guest 双架构 ELF）落盘 workspace/tools/vm/released/
/// ——「用的时候释放」，分发面只剩单个插件库文件。
#[cfg(feature = "vm")]
mod vm_resources;

/// 插件库文件查找 + v4 签名闸（无 feature 门；PluginLibSpec 参数化
/// 插件名）——VM（vm_plugin_lib 薄壳）与 roaming（roaming_plugin_loader）
/// 两个装载臂的统一定义。
mod plugin_lib;

/// plugin_roaming 宿主装载器（C-ABI 解冻第二例：新式交互插件样板——
/// 常驻服务 + 同步 FFI + vtable 双向回调；起 feature 门已删，恒编译）。
/// 装载/调用/停机三面：QUIC 中继服务端面自起经本装载器
/// 走插件（iroh 家族重依赖随迁出主二进制）。
mod roaming_plugin_loader;

/// plugin_mail 宿主装载器（C-ABI 解冻第四例：邮件基础设施——SMTP/POP3
/// 服务端 + 客户端发信；roaming 同款装载纪律，恒编译）。双闸：总闸
/// `config.mail.json` enabled（缺省 false）+ 名册开关（config.plugin.native.json）；
/// password_ref 宿主解析注入（插件不见 vault）；notify/audit 经静态槽分发。
mod mail_plugin_loader;

/// 邮件通知钩子（B3 消费点静态槽：estop 急停通知 + board 预算熔断通知；
/// config.mail.json notify 段白名单驱动，缺省静默）。
mod mail_notify;

/// 安全告警 mail 出口（拦截处置闭环批2）：alert hub "mail" 出口——告警
/// 事件直写 mail 插件档案库（security 分库 .eml，与框架无关且框架无法
/// 抹除的证据面）；handle 缺席静默跳过，热装载后自动生效。随 security
/// feature 裁剪（出口唯一装配点在 services.rs security 闸内）。
#[cfg(feature = "security")]
mod gateway_alert_mail;

/// `mail` agent 工具（B4：单工具三 action send/list/read——无 delete，
/// schema 层面不存在；min_tier=normal 双闸；handle 缺席 = 不注册）。
#[cfg(feature = "mail")]
mod mail_tool;

/// plugin_resources 宿主装载器（C-ABI 解冻第三例：纯数据资源载体——无
/// init/vtable/停机语义，装载即静止）。附加资源统一载体（首例 persona-catalog
/// 快照），缺席 = 消费方诚实降级纯在线。
mod resources_plugin_loader;

/// webchat 进程内 Provider（M1.5）：`protocol = "webchat"` 模型条目的
/// 执行体——gateway 装配期经 lane hook 注入（独立子命令保留第三方
/// OpenAI 借用面，两形态同一 Engine）。
#[cfg(feature = "webchat")]
mod webchat_provider;

/// webchat gateway 装配桥（M1.5）：引擎单例构造 + lane hook 注入 +
/// WSAPI 面适配器（`webchat.*` 三命令后端）。tiangong_gateway 同构。
#[cfg(feature = "webchat")]
mod webchat_gateway;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

// Embed all config templates at compile time (mirrors Go's //go:embed config)
// pub(crate)：onboard 提取模块（commands/onboard.rs）共用同一份嵌入常量，
// 不二次 include_str。
pub(crate) const CONFIG_DEFAULT: &str = include_str!("../config/config.default.json");
pub(crate) const CONFIG_MCP_DEFAULT: &str = include_str!("../config/config.mcp.default.json");
pub(crate) const CONFIG_CLUSTER_DEFAULT: &str =
    include_str!("../config/config.cluster.default.json");
pub(crate) const CONFIG_QUIC_DEFAULT: &str = include_str!("../config/config.quic.default.json");
pub(crate) const CONFIG_SKILLS_DEFAULT: &str = include_str!("../config/config.skills.default.json");
pub(crate) const CONFIG_SCANNER_DEFAULT: &str =
    include_str!("../config/config.scanner.default.json");
pub(crate) const CONFIG_ENHANCED_MEMORY_DEFAULT: &str =
    include_str!("../config/config.enhanced_memory.default.json");
pub(crate) const CONFIG_CHAT_DEFAULT: &str = include_str!("../config/config.chat.default.json");
pub(crate) const CONFIG_FORGE_DEFAULT: &str = include_str!("../config/config.forge.default.json");
pub(crate) const CONFIG_SECURITY_WINDOWS: &str =
    include_str!("../config/config.security.windows.json");
pub(crate) const CONFIG_SECURITY_LINUX: &str = include_str!("../config/config.security.linux.json");
pub(crate) const CONFIG_SECURITY_DARWIN: &str =
    include_str!("../config/config.security.darwin.json");
pub(crate) const CONFIG_SECURITY_OTHER: &str = include_str!("../config/config.security.other.json");

// Embed personality files at compile time
pub(crate) const DEFAULT_IDENTITY: &str = include_str!("../default/IDENTITY.md");
pub(crate) const DEFAULT_SOUL: &str = include_str!("../default/SOUL.md");
pub(crate) const DEFAULT_USER: &str = include_str!("../default/USER.md");
pub(crate) const DEFAULT_IDENTITY_CLUSTER: &str = include_str!("../default/IDENTITY_Cluster.md");
#[cfg(feature = "cluster")]
const CLUSTER_IDENTITY_TEMPLATE: &str = include_str!("../config/IDENTITY.cluster.template.md");

#[derive(Parser)]
#[command(
    name = "nemesisbot",
    version,
    about = "NemesisBot - Personal AI Agent System"
)]
struct Cli {
    /// Use local directory for config (.nemesisbot in current dir)
    #[arg(long)]
    local: bool,

    /// 无参 = 直启 gateway（双击直启语义）：home 缺失自动
    /// auto-init（种子语义，不 clobber 用户文件）、无 LLM 降级启动
    /// （NullProvider）、双击场景无窗重生 + 托盘 + 自动开 Dashboard。
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize configuration and workspace
    Onboard {
        /// Use default configuration (also accepts `onboard default` as positional argument)
        #[arg(long, short)]
        default: bool,

        /// Optional subcommand: "default" for default configuration
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// Start the gateway server
    Gateway {
        /// Enable debug logging
        #[arg(short, long)]
        debug: bool,
        /// Disable all logging
        #[arg(short, long)]
        quiet: bool,
        /// Disable console output (file only)
        #[arg(long)]
        no_console: bool,
        /// 反向桥纯中继模式（goal：反向桥与多设备汇聚）：只起 web server
        /// （状态页 + /bridge + /d/ 转发），不起本地 agent/board/集群——
        /// 状态页即全部 UI。需要 bridge.server.token 非空（空则拒绝启动）。
        #[arg(long)]
        relay: bool,
        /// QUIC 纯中继模式（统一入口；与 `quic relay` 分类管理入口同源同一
        /// 实现）：只跑自建 iroh 中继，不起本地 agent/board/集群/discovery。
        /// 读 config.quic.json relay 段；token 空 = 拒绝启动（fail-closed）。
        #[arg(long)]
        quic_relay: bool,
    },
    /// Run a single headless agent task and exit (no ports, no gateway;)
    Run {
        /// Task prompt. Omit (or pass `-`) to read the task from stdin.
        task: Option<String>,

        /// Workspace root for this run (default: <home>/workspace)
        #[arg(long)]
        workspace: Option<std::path::PathBuf>,

        /// Working mode: plan (read-only, writes confined to plans/) or build
        #[arg(long)]
        mode: Option<String>,

        /// Output format: text (default) or json (NDJSON event stream)
        #[arg(long)]
        format: Option<String>,

        /// Tool-turn budget for this task (0 = use config default)
        #[arg(long)]
        max_turns: Option<u32>,

        /// Model override for this run (must exist in model_list)
        #[arg(long)]
        model: Option<String>,

        /// Print reasoning/thinking-chain lines (round-level): json format
        /// emits extra `thinking` NDJSON rows; text format prints
        /// `[thinking]`-prefixed lines on stderr. Default off.
        #[arg(long)]
        thinking: bool,
    },
    /// Run the ACP agent server over stdio (ACP editors/clients;)
    Acp,
    /// Launch the webchat gateway: a local OpenAI-compatible endpoint that
    /// drives web chat sites via a real browser (feature = webchat;)
    #[cfg(feature = "webchat")]
    Webchat {
        /// 站点名（必填）：只装配该站点适配器起网关。可用站点报错文案
        /// 即发现机制——缺省/错名报错并列出可用清单。
        site: String,
        /// Bind address override (default: <home>/webchat/config.toml
        /// server.bind or 127.0.0.1:15750)
        #[arg(long)]
        bind: Option<String>,
    },
    /// Expose NemesisBot capabilities as a stdio MCP server (; Claude
    /// Code / Cursor etc. connect with zero changes; same-source security)
    McpServe,
    /// Interact with the agent directly
    Agent {
        #[command(subcommand)]
        subcommand: Option<commands::agent::AgentSetCommand>,
        /// Send a single message and exit
        #[arg(short, long)]
        message: Option<String>,
        /// Session key
        #[arg(short, long, default_value = "cli:default")]
        session: String,
        /// Enable debug logging
        #[arg(short, long)]
        debug: bool,
        /// Disable all logging
        #[arg(short, long)]
        quiet: bool,
        /// Disable console output (file only)
        #[arg(long)]
        no_console: bool,
    },
    /// Show system status
    Status,
    /// Read asset inventory snapshot / AI-BOM view (gateway-generated)
    Assets {
        #[command(subcommand)]
        action: commands::assets::AssetsAction,
    },
    /// Search conversation history across sessions (full-text search)
    #[cfg(feature = "history-search")]
    History {
        #[command(subcommand)]
        action: commands::history::HistoryAction,
    },
    /// Manage conversation sessions (fork a session at a turn boundary)
    Session {
        #[command(subcommand)]
        action: commands::session::SessionAction,
    },
    /// Manage communication channels
    Channel {
        #[command(subcommand)]
        action: commands::channel::ChannelAction,
    },
    /// Manage bot cluster
    #[cfg(feature = "cluster")]
    Cluster {
        #[command(subcommand)]
        action: commands::cluster::ClusterAction,
    },
    /// Manage CORS configuration
    Cors {
        #[command(subcommand)]
        action: commands::cors::CorsAction,
    },
    /// Manage LLM models
    Model {
        #[command(subcommand)]
        action: commands::model::ModelAction,
    },
    /// Manage scheduled tasks
    Cron {
        #[command(subcommand)]
        action: commands::cron::CronAction,
    },
    /// Manage MCP servers
    Mcp {
        #[command(subcommand)]
        action: commands::mcp::McpAction,
    },
    /// Manage security settings
    #[cfg(feature = "security")]
    Security {
        #[command(subcommand)]
        action: commands::security::SecurityAction,
    },
    /// Manage logging configuration
    Log {
        #[command(subcommand)]
        action: commands::log::LogAction,
    },
    /// Manage authentication
    #[cfg(feature = "auth")]
    Auth {
        #[command(subcommand)]
        action: commands::auth::AuthAction,
    },
    /// Migrate model API keys into credentials.yaml references.
    /// NOTE: model API keys — distinct from `auth`'s OAuth credential store.
    Credentials {
        #[command(subcommand)]
        action: commands::credentials::CredentialsAction,
    },
    /// Encrypted credential vault：通用秘密加密存储，list 永不见值。
    #[cfg(feature = "security")]
    Vault {
        #[command(subcommand)]
        action: commands::vault::VaultAction,
    },
    /// Manage skills
    Skills {
        #[command(subcommand)]
        action: commands::skills::SkillsAction,
    },
    /// Manage self-learning module
    #[cfg(feature = "forge")]
    Forge {
        #[command(subcommand)]
        action: commands::forge::ForgeAction,
    },
    /// Manage user habit profile (自进化 B 线)
    #[cfg(feature = "forge")]
    Profile {
        #[command(subcommand)]
        action: commands::profile::ProfileAction,
    },
    /// Query the connector registry / receipts / paper ledger (read-only)
    #[cfg(feature = "connectors")]
    Connector {
        #[command(subcommand)]
        action: commands::connector::ConnectorAction,
    },
    /// Manage the managed-agent board (issues)
    #[cfg(feature = "board")]
    Issue {
        #[command(subcommand)]
        action: commands::issue::IssueAction,
    },
    /// Mail infrastructure (status / list / send / addr registry)
    #[cfg(feature = "mail")]
    Mail {
        #[command(subcommand)]
        action: commands::mail::MailAction,
    },
    /// Manage board autopilot rules (cron-triggered issue creation)
    #[cfg(feature = "board")]
    Autopilot {
        #[command(subcommand)]
        action: commands::autopilot::AutopilotAction,
    },
    /// Export a self-contained task dossier (issue tree / project records)
    #[cfg(feature = "board")]
    Dossier {
        #[command(subcommand)]
        action: commands::dossier::DossierAction,
    },
    /// Manage DAG workflows
    #[cfg(feature = "workflow")]
    Workflow {
        #[command(subcommand)]
        action: commands::workflow::WorkflowAction,
    },
    /// Manage virus scanner
    #[cfg(feature = "scanner")]
    Scanner {
        #[command(subcommand)]
        action: commands::scanner::ScannerAction,
    },
    /// Manage WASM plugins (install / enable / sign / trust)
    #[cfg(feature = "plugins-wasm")]
    Plugin {
        #[command(subcommand)]
        action: commands::plugin::PluginAction,
    },
    /// Sandboxie sandbox management (install / uninstall / status)
    #[cfg(feature = "sandbox")]
    Sandbox {
        #[command(subcommand)]
        action: commands::sandbox::SandboxCommand,
    },
    /// QUIC management (keygen / status / relay server; 与集群解耦——
    /// relay 走 plugin_roaming 装载，插件缺席 = 动态隐藏 + 显式调用诚实报错)
    Quic {
        #[command(subcommand)]
        action: commands::quic::QuicAction,
    },
    /// System integration (register / unregister / status / cert；安装器
    /// spawn 契约面——安装器只搬文件，系统集成在本命令组执行)
    System {
        #[command(subcommand)]
        action: commands::system::SystemCommand,
    },
    /// VM environment bootstrap (install QEMU / enable accel / status / build image)
    #[cfg(feature = "vm")]
    Vm {
        #[command(subcommand)]
        action: commands::vm::VmCommand,
    },
    /// Evaluate a prompt / skill's runtime behaviour in a sandbox and assess
    /// the report (rules-driven risk / safe / unknown verdict)
    #[cfg(feature = "eval")]
    Eval {
        #[command(subcommand)]
        action: commands::eval::EvalAction,
    },
    /// 紫微系统：三方程序受控接管（【万物皆工具】；config ziwei.enabled 默认关）
    #[cfg(feature = "ziwei")]
    Ziwei {
        #[command(subcommand)]
        action: commands::ziwei::ZiweiCommand,
    },
    /// Manage local voice pipeline
    #[cfg(feature = "voice")]
    Voice {
        #[command(subcommand)]
        action: commands::voice::VoiceAction,
    },
    /// Manage enhanced memory
    #[cfg(feature = "memory")]
    Memory {
        #[command(subcommand)]
        action: commands::memory::MemoryAction,
    },
    /// Manage durable self-paced loops (create/list/show/pause/resume/update/remove)
    #[cfg(feature = "loop")]
    // BUG-20261125-077 契约对齐：模块注释/README/交付计划/WSAPI（loop.*）四面
    // 全叫 `loop`，clap 变体名派生的 `loops` 是异常项（Rust 关键字规避的惯性
    // 命名）——显式 rename 主名 `loop`，`loops` 留 alias 兼容既有调用者。
    #[command(name = "loop", alias = "loops")]
    Loops {
        #[command(subcommand)]
        action: commands::loops::LoopAction,
    },
    /// Manage AI personas
    Persona {
        #[command(subcommand)]
        action: commands::persona::PersonaAction,
    },
    /// Graceful shutdown
    Shutdown,
    /// Version self-update channel (check latest Release / apply via running
    /// gateway / show journal + fuse state)
    #[cfg(feature = "selfupdate")]
    Selfupdate {
        #[command(subcommand)]
        action: commands::selfupdate::SelfupdateCommand,
    },
    /// Migrate from OpenClaw
    #[cfg(feature = "migrate")]
    Migrate {
        #[command(flatten)]
        options: commands::migrate::MigrateOptions,
    },
    /// Show version information
    Version,
    /// Open the dashboard UI
    Dashboard,
    /// Emergency stop — freeze all agent activity (kill switch).
    /// Bare `estop` engages; `--release` resumes; `--status` queries.
    Estop {
        /// Release the e-stop (resume agent activity). Default action is to engage.
        #[arg(long)]
        release: bool,
        /// Query e-stop status without changing it.
        #[arg(long)]
        status: bool,
    },
    /// Taiwei subsystem actions (static-link slot; installer spawn channel +
    /// transparency status; absent entirely when the TaiWei static lib is
    /// not built — plain open-source builds never expose this subcommand).
    #[cfg(nb_taiwei)]
    Taiwei {
        #[command(subcommand)]
        action: crate::taiwei_bridge::TaiweiAction,
    },
    /// Internal test commands (hidden)
    #[cfg(feature = "desktop")]
    #[command(hide = true)]
    Test {
        #[command(subcommand)]
        action: commands::test_cmd::TestAction,
    },
}

#[cfg(not(target_os = "macos"))]
fn main() -> Result<()> {
    // 停机窗口 panic / 退出拖挂根修：`#[tokio::main]` 的
    // runtime drop 是「立即 shutdown + 无限等」——gateway 停机后残余的
    // 孤儿任务（llm_bridge 在飞 LLM 调用、heartbeat interval 循环、直调
    // 回合等）一旦被唤醒去注册新 timer，就撞 "A Tokio 1.x context was
    // found, but it is being shutdown" panic；若有任务卡死，drop 的无限
    // 等待则直接拖住进程退出（r9 gateway boot 测试7 个停机 panic +
    // r10 子进程 90s 不退出）。手工 runtime + shutdown_timeout：服务自身
    // 的优雅停机链（BotService/AgentLoop stop）不变，main 返回后给残余
    // 任务最多 5s 自然收尾（窗口内 runtime 正常运行，timer 注册合法），
    // 超时硬砍——任务是 drop 的不是再 poll 的，两种症状都消失。短命命令
    // （model add 等）无残余任务，shutdown_timeout 立即返回零开销。
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(async_main());
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    result
}

/// 角色短路条件 = env 标记 **且无 CLI args**。
///
/// gateway/eval spawn 的角色子进程无子命令（"spawned with no subcommand"
/// 前提），而 CLI 嵌套（executor/eval 盒内工具再 spawn `nemesisbot <sub>`）
/// 会从父进程继承污染的 NEMESISBOT_ROLE env——只认 env 会把用户 CLI 调用
/// 劫持进角色 worker（静默等协议输入或连失效管道，子命令从未执行）。带
/// 子命令 = 正常 CLI，不短路。该条件是最后一道结构防线：spawn 侧 env 剥
/// 除（env_sanitize 闸 / exec_world 表）都靠家族清点维护，漏一个点或用户
/// 关闸（`security.sanitize_child_env=false`）即破；args 条件在入口处
/// 一次性堵死全部形态。
fn executor_role_short_circuit(role: &str) -> bool {
    // args_os 而非 args：非 UTF-8 参数时 args() panic（入口第一行就炸，
    // clap 的 args_os 安全解析根本到不了）。is_none 语义不变。
    std::env::args_os().nth(1).is_none() && std::env::var("NEMESISBOT_ROLE").as_deref() == Ok(role)
}

#[cfg(not(target_os = "macos"))]
async fn async_main() -> Result<()> {
    // Executor role short-circuit: if spawned as a tool-executor child (env
    // NEMESISBOT_ROLE=executor, set by the gateway's ExecutorChannel when it
    // spawns a child per tool call), run the executor entrypoint instead of CLI
    // dispatch. Must precede Cli::parse_from — the child is spawned with no
    // subcommand. The early return also prevents any fork loop: the child never
    // reaches the gateway code that spawns executors.
    // 短路同时要求无 CLI args——见 helper 文档。
    if executor_role_short_circuit("executor") {
        return exec_worker::run().await;
    }

    // Eval-agent role short-circuit: spawned inside the NemesisEvalBox sandbox
    // by `nemesisbot eval` (via Start.exe). Same pattern as the executor role —
    // no CLI parsing, workspace comes from env, never runs path resolution.
    #[cfg(feature = "eval")]
    {
        if executor_role_short_circuit("eval-agent") {
            common::ensure_default_logger();
            // BUG-20261115-023：eval 装配走 build_agent_loop（可能 spawn
            // profile sweep 常驻循环），退出前收口终态令牌防 re-park timer。
            let result = eval_worker::run().await;
            crate::commands::gateway::shutdown::cancel_terminal_tasks();
            return result;
        }
    }

    // Early check for child mode (--multiple flag) before any CLI parsing.
    // This allows the parent process to self-spawn a child that loads plugin-ui.dll.
    #[cfg(feature = "desktop")]
    {
        if nemesis_desktop::child_mode::has_child_mode_flag() {
            match nemesis_desktop::child_mode::run_child_mode().await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    eprintln!("[Child] Error: {}", e);
                    std::process::exit(1);
                }
            }
        }
    }

    // Pre-parse --local from all args (Go-compatible: --local can appear anywhere).
    // Go strips --local from os.Args before command dispatch, so we do the same.
    // args_os+lossy 而非 args：非 UTF-8 参数 panic 面（见 executor_role_short_circuit）。
    let mut local_mode = false;
    let filtered_args: Vec<String> = common::args_os_to_lossy(std::env::args_os())
        .into_iter()
        .filter(|arg| {
            if arg == "--local" {
                local_mode = true;
                false
            } else {
                true
            }
        })
        .collect();

    let mut cli = parse_cli(filtered_args);
    if local_mode {
        cli.local = true;
        // 提示行必须走 stderr——`run --format json` 的
        // stdout 是纯 NDJSON 契约（`run` 文本模式 stdout 只承载最终回复、
        // `acp` stdout 是 JSON-RPC 协议行），println 污染首行即炸消费方解析。
        eprintln!("Local mode enabled: using ./.nemesisbot");
    }

    // 签名验证启动自验（接入计划）：Cli::parse 之后、任何命令装配之前——
    // gateway / run / acp 及其余子命令同源覆盖。必须在双击直启 respawn 之前：
    // enforce 拒启要对启动者可见，不能藏进 detached 子进程。
    // executor / eval-agent 子进程已在上方短路，不重复自验（由已验父进程派生）。
    verify_policy::self_check_and_enforce(local_mode);

    // 双击直启：无参/`gateway` 语义且独占新控制台（双击 exe
    // 形态）→ 无窗重生 DETACHED_PROCESS 子进程后本进程退出；子进程带
    // NEMESISBOT_BARE_CHILD 跳过检测继续跑。其他子命令保持控制台输出
    // （短命 CLI 操作，双击场景用户需要看到输出）。
    if is_gateway_launch(&cli)
        && std::env::var(common::BARE_CHILD_ENV).is_err()
        && common::console_is_solo_fresh()
        && common::try_respawn_detached()
    {
        std::process::exit(0);
    }

    // 真机验收修复：把 CLI 解析出的 home 同步进 nemesis-path
    // 的进程单例（default_path_manager）。该单例独立解析 home，而
    // `set_local_mode` 从未被本二进制调用 —— exe 旁存在 `.nemesisbot` 的部署
    // （bin_windows / --local 多实例）里，单例按 exe-dir 优先级抢在 cwd 之前，
    // 导致 boundary 事件 / replay ledger / session_logs / history_search 写进
    // exe 同级的另一个 home（跨实例数据串写；config/session 等走 DI 的路径
    // 不受影响，所以才隐蔽）。`set_home_dir` 是 OnceLock 初始化后唯一的运行时
    // 重定向缝；非 --local 时与单例自身解析结果一致，是无害的 no-op。
    nemesis_path::default_path_manager().set_home_dir(common::resolve_home(local_mode));

    // Lazy logging initialization:
    // Commands like gateway/agent call init_logger_from_config() internally
    // which reads config.json and configures tracing properly. We must NOT init
    // a global subscriber here because tracing only allows ONE global init — if we
    // called try_init() here, the config-based init in those commands would silently
    // fail and all logging configuration (level, console, file) would be ignored.
    //
    // Instead, we use a helper function that inits a default subscriber only once
    // and is called by commands that don't have their own config-based init.

    // BUG-20261115-023：命令收尾统一收口常驻循环终态令牌——gateway 路径
    // 已在 Step 24 提前 cancel（幂等无害）；run/acp 等 headless 命令经
    // build_agent_loop 也可能 spawn profile sweep 常驻循环，退出前 cancel
    // 防裸 Drop 语义 runtime 的 shutdown 最后 poll re-park timer 撞 panic。
    let result = run_command(cli).await;
    crate::commands::gateway::shutdown::cancel_terminal_tasks();
    result
}

/// CLI 解析单点（非 mac / mac 双入口同源）：动态隐藏后 parse。
/// `parse_from` 的错误即退出语义由 `try_get_matches_from` + `e.exit()` 保真。
fn parse_cli(args: Vec<String>) -> Cli {
    // mut 仅被动态隐藏消费（非隐藏路径无变异——不靠裸 allow 压真实告警）。
    let mut cmd = Cli::command();
    {
        cmd = maybe_hide_quic_relay_entries(cmd);
    }
    let matches = cmd.try_get_matches_from(args).unwrap_or_else(|e| e.exit());
    Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit())
}

/// plugin_roaming 缺席时动态隐藏 QUIC 服务端面入口（动态隐藏 +
/// 显式调用诚实报错双保险——hide 只影响 help/补全可见性，显式传参仍可
/// 解析，落到运行时诚实报错）。纯文件探测（不 dlopen）；
/// `quic relay` 子命令与 `gateway --quic-relay` 旗标同源隐藏。
/// clap `mut_subcommand`/`mut_arg` 按 self 值消费——整函数传值返回。
fn maybe_hide_quic_relay_entries(mut cmd: clap::Command) -> clap::Command {
    if crate::roaming_plugin_loader::roaming_plugin_present() {
        return cmd;
    }
    cmd = cmd.mut_subcommand("quic", |quic| {
        quic.mut_subcommand("relay", |relay| relay.hide(true))
    });
    cmd.mut_subcommand("gateway", |gw| gw.mut_arg("quic_relay", |a| a.hide(true)))
}

/// 双击直启判定：无参（None）或显式 gateway——都按 gateway 语义长驻，
/// 双击独占新控制台时值得无窗重生（见 non-mac 入口的 respawn 块）。
fn is_gateway_launch(cli: &Cli) -> bool {
    matches!(cli.command, None | Some(Commands::Gateway { .. }))
}

/// macOS entry point.
///
/// winit's `EventLoop` must be created and run on the process main thread on
/// macOS (no `with_any_thread` escape hatch). We therefore cannot use
/// `#[tokio::main]` (which owns the main thread for its runtime): instead we
/// build a multi-thread runtime manually, run the gateway on a worker thread,
/// and hand the system tray to the main thread so its event loop runs there.
#[cfg(target_os = "macos")]
fn main() -> Result<()> {
    // Executor role short-circuit (see the non-mac entry for rationale). macOS
    // main is sync, so drive the async executor entrypoint on a current-thread
    // runtime. The executor never needs the main-thread tray handoff.
    // 短路同时要求无 CLI args（helper 文档）。
    if executor_role_short_circuit("executor") {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        // 限时收尾（同非 mac 入口根修）：runtime drop = 立即
        // shutdown + 无限等，停机窗口里被唤醒任务的 timer 注册撞
        // TimerEntry panic。窗口内 runtime 正常运行，timer 注册合法。
        let result = rt.block_on(exec_worker::run());
        rt.shutdown_timeout(std::time::Duration::from_secs(5));
        return result;
    }

    // Eval-agent role short-circuit (see the non-mac entry for rationale).
    #[cfg(feature = "eval")]
    {
        if executor_role_short_circuit("eval-agent") {
            common::ensure_default_logger();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let result = rt.block_on(eval_worker::run());
            // BUG-20261115-023：eval 装配走 build_agent_loop（可能 spawn
            // profile sweep 常驻循环），退出前收口终态令牌防 re-park timer。
            crate::commands::gateway::shutdown::cancel_terminal_tasks();
            rt.shutdown_timeout(std::time::Duration::from_secs(5));
            return result;
        }
    }

    // macOS: winit's EventLoop must run on the process main thread. We run the
    // gateway on a dedicated OS thread with its OWN multi-thread runtime and
    // drive it via `block_on` (NOT `tokio::spawn`), so the gateway's future
    // does NOT have to be `Send` — preserving the same property the old
    // `#[tokio::main]`'s `block_on` had (gateway::run holds std MutexGuards
    // across awaits, e.g. CronService). The main thread stays free for the tray.

    // Child mode must run on the main thread (wry/tao also require it on macOS).
    #[cfg(feature = "desktop")]
    if nemesis_desktop::child_mode::has_child_mode_flag() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = rt.block_on(nemesis_desktop::child_mode::run_child_mode());
        rt.shutdown_timeout(std::time::Duration::from_secs(5));
        return match result {
            Ok(()) => Ok(()),
            Err(e) => {
                eprintln!("[Child] Error: {}", e);
                std::process::exit(1);
            }
        };
    }

    // Same `--local` pre-parse as the non-mac entry (Go-compatible: `--local`
    // may appear anywhere; we strip it before clap parsing).
    // args_os+lossy 而非 args：非 UTF-8 参数 panic 面（见 executor_role_short_circuit）。
    let mut local_mode = false;
    let filtered_args: Vec<String> = common::args_os_to_lossy(std::env::args_os())
        .into_iter()
        .filter(|arg| {
            if arg == "--local" {
                local_mode = true;
                false
            } else {
                true
            }
        })
        .collect();
    let mut cli = parse_cli(filtered_args);
    if local_mode {
        cli.local = true;
        // 提示行必须走 stderr——`run --format json` 的
        // stdout 是纯 NDJSON 契约（`run` 文本模式 stdout 只承载最终回复、
        // `acp` stdout 是 JSON-RPC 协议行），println 污染首行即炸消费方解析。
        eprintln!("Local mode enabled: using ./.nemesisbot");
    }

    // 签名验证启动自验（接入计划）：Cli::parse 之后、任何命令装配之前——
    // gateway / run / acp 及其余子命令同源覆盖。必须在双击直启 respawn 之前：
    // enforce 拒启要对启动者可见，不能藏进 detached 子进程。
    // executor / eval-agent 子进程已在上方短路，不重复自验（由已验父进程派生）。
    verify_policy::self_check_and_enforce(local_mode);

    // 真机验收修复：与非 mac 入口同构 —— 把解析出的 home
    // 同步进 nemesis-path 进程单例（详见非 mac 入口同位置的注释）。
    nemesis_path::default_path_manager().set_home_dir(common::resolve_home(local_mode));

    // Only the Gateway command needs the main-thread tray handoff.
    // 双击直启：无参（None）= gateway 语义，同样需要托盘
    // 主线程 handoff。
    if matches!(&cli.command, None | Some(Commands::Gateway { .. })) {
        let tray_rx = nemesis_desktop::main_thread_handoff::init();

        // Run the gateway on a dedicated thread. It builds its own multi-thread
        // runtime and drives run_command via `block_on`, so run_command's future
        // need not be Send (it never had to be under the old #[tokio::main]).
        let gateway_handle = std::thread::Builder::new()
            .name("nemesisbot-gateway".into())
            .spawn(move || {
                let gw_rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()?;
                // 限时收尾（根修，同非 mac 入口）：此前的
                // `gw_rt` 在闭包尾直接 drop = `#[tokio::main]` 的「立即
                // shutdown + 无限等」原样保留——gateway 停机后残余孤儿
                // 任务被唤醒注册 timer 撞 TimerEntry panic；任务卡死则
                // 无限等待拖住退出。shutdown_timeout 给残余任务最多 5s
                // 自然收尾后硬砍。
                let result = gw_rt.block_on(run_command(cli));
                gw_rt.shutdown_timeout(std::time::Duration::from_secs(5));
                result
            })
            .expect("failed to spawn gateway thread");

        // Block the main thread (no runtime needed — std channel) until the
        // gateway hands off the tray, or the gateway thread finishes first. In
        // the early-finish case the gateway's TrayChannelGuard has closed the
        // channel, so recv() returns Err and we skip the tray loop entirely.
        let tray_opt = tray_rx.recv().ok();
        if let Some(tray) = tray_opt {
            // Runs the winit EventLoop on the main thread until el.exit()
            // (quit menu item, or request_exit() from the gateway after cleanup).
            tray.run_on_current_thread();
        }

        // Ensure gateway cleanup completes before the process exits.
        return match gateway_handle.join() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(e),
            Err(panic_err) => {
                eprintln!("[main:macos] Gateway thread panicked: {:?}", panic_err);
                std::process::exit(1);
            }
        };
    }

    // Non-Gateway commands: run normally on the main thread.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(run_command(cli));
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    result
}

/// Shared command dispatch, used by both the `#[tokio::main]` entry
/// (Windows / Linux) and the macOS manual-runtime entry.
async fn run_command(cli: Cli) -> Result<()> {
    // point `yaml:<alias>` api_key references at this home's
    // workspace/config/credentials.yaml. Resolution reads the file
    // per-operation (mirroring `env:VAR`), so one assignment at process
    // start covers every later resolve in this process (gateway runtime,
    // web handlers, cluster agents, CLI commands).
    {
        let cred_home = common::resolve_home(cli.local);
        nemesis_config::credentials::set_global_credentials_path(
            nemesis_config::credentials::credentials_path_for_home(&cred_home),
        );
        // vault：`vault:<alias>` 解析器同点注入（见 vault_runtime）。
        #[cfg(feature = "security")]
        crate::vault_runtime::install(&cred_home);
    }

    // 双击直启：无参 = gateway 语义 + auto-init + 自动开
    // Dashboard（BARE_LAUNCH env 标记，gateway 启动完成后消费）。显式
    // `nemesisbot gateway` 不带标记——那是 server 语义，不弹窗口。
    // 在 dispatch 前归一化，全部 match 臂保持原样。
    let command = match cli.command {
        Some(cmd) => cmd,
        None => {
            // SAFETY: 进程启动单线程阶段（dispatch 前），无并发读者。
            unsafe { std::env::set_var(common::BARE_LAUNCH_ENV, "1") };
            Commands::Gateway {
                debug: false,
                quiet: false,
                no_console: false,
                relay: false,
                quic_relay: false,
            }
        }
    };

    match command {
        Commands::Onboard { default, args } => {
            // BUG-20261129-045（BUG-20261125-046 同族）：唯一漏装 default
            // logger 的命令臂——onboard.rs prompt-eval 扫描段（Step 10c）的
            // skipped info 与 Seed 模式外的失败原因全在无 subscriber 时不可逆
            // 静默丢失；Skipped(reason) 分支只有 tracing 无 println，CLI 用户
            // 看不到 prompt-eval 为何没跑。
            common::ensure_default_logger();
            // Support both `onboard default` (Go-compatible) and `onboard --default`
            let use_default = default || args.iter().any(|a| a == "default");
            let home = common::resolve_home(cli.local);

            // `onboard template <场景>`（安全模板）：分级 × 场景安全预设。
            if let Some(pos) = args.iter().position(|a| a == "template") {
                let scenario_str = args.get(pos + 1).map(String::as_str).unwrap_or("");
                let scenario =
                    commands::onboard::SecurityScenario::parse(scenario_str).unwrap_or_else(|| {
                        eprintln!(
                            "未知场景 {:?}。可用场景：personal / dev / server / iot\n用法：nemesisbot onboard template <场景>",
                            scenario_str
                        );
                        std::process::exit(2);
                    });
                println!(
                    "Initializing NemesisBot with security template '{}'...",
                    scenario_str
                );
                commands::onboard::onboard_template(&home, cli.local, scenario)?;
                return Ok(());
            }

            if use_default {
                println!("Initializing NemesisBot with default settings...");
            } else {
                // BUG-20261212-112：裸 `onboard` 与 `onboard default` 走完全
                // 相同的 12 步默认初始化（无交互向导），旧文案谎称交互式
                // 配置——诚实告知实际行为与默认配置的落点。
                println!(
                    "Initializing NemesisBot with default settings (interactive wizard not implemented; both `onboard` and `onboard default` apply the same defaults)..."
                );
            }

            // 双击直启 goal：12 步初始化序列提取到
            // commands/onboard.rs（CLI 覆盖语义与 gateway auto-init 种子
            // 语义共用同一实现；此处 CLI 路径行为不变）。
            commands::onboard::onboard_default(
                &home,
                cli.local,
                commands::onboard::OnboardMode::Cli,
            )?;
        }

        Commands::Gateway {
            debug,
            quiet,
            no_console,
            relay,
            quic_relay,
        } => {
            // Build extra args for logger from flags
            let mut gateway_args: Vec<String> = Vec::new();
            if debug {
                gateway_args.push("--debug".to_string());
            }
            if quiet {
                gateway_args.push("--quiet".to_string());
            }
            if no_console {
                gateway_args.push("--no-console".to_string());
            }
            commands::gateway::run(cli.local, relay, quic_relay, &gateway_args).await?;
        }
        Commands::Agent {
            subcommand,
            message,
            session,
            debug,
            quiet,
            no_console,
        } => {
            commands::agent::run(
                subcommand, message, session, debug, quiet, no_console, cli.local,
            )
            .await?;
        }
        Commands::Status => {
            common::ensure_default_logger();
            commands::status::run(cli.local)?;
        }
        Commands::Assets { action } => {
            common::ensure_default_logger();
            commands::assets::run(action, cli.local)?;
        }
        #[cfg(feature = "history-search")]
        Commands::History { action } => {
            common::ensure_default_logger();
            commands::history::run(action, cli.local).await?;
        }
        Commands::Session { action } => {
            common::ensure_default_logger();
            commands::session::run(action, cli.local).await?;
        }
        Commands::Channel { action } => {
            common::ensure_default_logger();
            commands::channel::run(action, cli.local)?;
        }
        #[cfg(feature = "cluster")]
        Commands::Cluster { action } => {
            common::ensure_default_logger();
            commands::cluster::run(action, cli.local).await?;
        }
        Commands::Cors { action } => {
            common::ensure_default_logger();
            commands::cors::run(action, cli.local)?;
        }
        Commands::Model { action } => {
            common::ensure_default_logger();
            commands::model::run(action, cli.local).await?;
        }
        Commands::Cron { action } => {
            common::ensure_default_logger();
            // gateway 在位守卫：运行中用 CLI 增删改会被 gateway 下次保存
            // 整体覆盖（静默丢失），拦下并指引 Dashboard / 先停 gateway。
            commands::cron::ensure_no_live_gateway(&action, cli.local).await?;
            commands::cron::run(action, cli.local)?;
        }
        Commands::Mcp { action } => {
            common::ensure_default_logger();
            commands::mcp::run(action, cli.local)?;
        }
        #[cfg(feature = "security")]
        Commands::Security { action } => {
            common::ensure_default_logger();
            commands::security::run(action, cli.local).await?;
        }
        Commands::Log { action } => {
            common::ensure_default_logger();
            commands::log::run(action, cli.local)?;
        }
        #[cfg(feature = "auth")]
        Commands::Auth { action } => {
            common::ensure_default_logger();
            commands::auth::run(action, cli.local).await?;
        }
        Commands::Credentials { action } => {
            common::ensure_default_logger();
            commands::credentials::run(action, cli.local).await?;
        }
        #[cfg(feature = "security")]
        Commands::Vault { action } => {
            common::ensure_default_logger();
            commands::vault::run(action, cli.local).await?;
        }
        Commands::Skills { action } => {
            common::ensure_default_logger();
            commands::skills::run(action, cli.local)?;
        }
        #[cfg(feature = "forge")]
        Commands::Forge { action } => {
            common::ensure_default_logger();
            commands::forge::run(action, cli.local)?;
        }
        #[cfg(feature = "forge")]
        Commands::Profile { action } => {
            common::ensure_default_logger();
            commands::profile::run(action, cli.local)?;
        }
        #[cfg(feature = "connectors")]
        Commands::Connector { action } => {
            common::ensure_default_logger();
            commands::connector::run(action, cli.local)?;
        }
        #[cfg(feature = "board")]
        Commands::Issue { action } => {
            common::ensure_default_logger();
            commands::issue::run(action, cli.local)?;
        }
        #[cfg(feature = "mail")]
        Commands::Mail { action } => {
            common::ensure_default_logger();
            commands::mail::run(action, cli.local).await?;
        }
        #[cfg(feature = "board")]
        Commands::Autopilot { action } => {
            common::ensure_default_logger();
            commands::autopilot::run(action, cli.local)?;
        }
        #[cfg(feature = "board")]
        Commands::Dossier { action } => {
            // BUG-20261125-046：唯一漏装 default logger 的命令臂——dossier
            // 路径上 BoardStore::open 的 msg_dedup 清扫 info/warn 与
            // archive_writer 的失败 warn 全部静默丢弃（tracing 无 subscriber
            // 时事件不可逆丢失），失败不可见违背全家族纪律。
            common::ensure_default_logger();
            commands::dossier::run(action, cli.local)?;
        }
        #[cfg(feature = "workflow")]
        Commands::Workflow { action } => {
            common::ensure_default_logger();
            commands::workflow::run(action, cli.local)?;
        }
        #[cfg(feature = "scanner")]
        Commands::Scanner { action } => {
            common::ensure_default_logger();
            commands::scanner::run(action, cli.local).await?;
        }
        #[cfg(feature = "plugins-wasm")]
        Commands::Plugin { action } => {
            common::ensure_default_logger();
            commands::plugin::run(cli.local, action).await?;
        }
        #[cfg(feature = "sandbox")]
        Commands::Sandbox { action } => {
            common::ensure_default_logger();
            commands::sandbox::run(action, cli.local).await?;
        }
        Commands::Quic { action } => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            if let Err(e) = commands::quic::run(&home, action).await {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::System { action } => {
            common::ensure_default_logger();
            if let Err(e) = commands::system::run(action) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        #[cfg(feature = "vm")]
        Commands::Vm { action } => {
            common::ensure_default_logger();
            commands::vm::run(action, cli.local).await?;
        }
        #[cfg(feature = "eval")]
        Commands::Eval { action } => {
            common::ensure_default_logger();
            commands::eval::run(action, cli.local).await?;
        }
        #[cfg(feature = "ziwei")]
        Commands::Ziwei { action } => {
            common::ensure_default_logger();
            commands::ziwei::run(action, cli.local).await?;
        }
        #[cfg(feature = "voice")]
        Commands::Voice { action } => {
            common::ensure_default_logger();
            commands::voice::run(action, cli.local)?;
        }
        #[cfg(feature = "memory")]
        Commands::Memory { action } => {
            common::ensure_default_logger();
            commands::memory::run(action, cli.local).await?;
        }
        #[cfg(feature = "loop")]
        Commands::Loops { action } => {
            common::ensure_default_logger();
            commands::loops::run(action, cli.local).await?;
        }
        Commands::Persona { action } => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            let workspace = common::workspace_path(&home);
            commands::persona::run(
                action,
                &home.to_string_lossy(),
                &workspace.to_string_lossy(),
            )
            .await?;
        }
        Commands::Shutdown => {
            common::ensure_default_logger();
            commands::shutdown::run(cli.local)?;
        }
        #[cfg(feature = "selfupdate")]
        Commands::Selfupdate { action } => {
            common::ensure_default_logger();
            commands::selfupdate::run(action, cli.local).await?;
        }
        #[cfg(feature = "migrate")]
        Commands::Migrate { options } => {
            common::ensure_default_logger();
            commands::migrate::run(options, cli.local)?;
        }
        Commands::Version => {
            common::ensure_default_logger();
            common::print_version_info();
        }
        Commands::Dashboard => {
            common::ensure_default_logger();
            if let Err(e) = commands::dashboard::run(cli.local).await {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Estop { release, status } => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            if let Err(e) = commands::estop::run(&home, release, status).await {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        #[cfg(nb_taiwei)]
        Commands::Taiwei { action } => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            let default_ws = common::workspace_path(&home);
            // 动作派发收敛为 FFI 单入口（2026-11-13 静态直链形态）：clap
            // 解析 → action JSON → taiwei 侧值集校验与执行。Err 文本原样
            // 打印 + 退码 1；emit 静默语义由 taiwei 侧内部消化（禁用/离线
            // 不是错误）。
            if let Err(e) = crate::taiwei_bridge::run_cli_action(action, &home, &default_ws) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Run {
            task,
            workspace,
            mode,
            format,
            max_turns,
            model,
            thinking,
        } => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            if let Err(e) = commands::run::run(
                &home, task, workspace, mode, format, max_turns, model, thinking,
            )
            .await
            {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Acp => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            if let Err(e) = commands::acp::run(&home).await {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        #[cfg(feature = "webchat")]
        Commands::Webchat { site, bind } => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            if let Err(e) = commands::webchat::run(&home, &site, bind).await {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::McpServe => {
            common::ensure_default_logger();
            let home = common::resolve_home(cli.local);
            if let Err(e) = commands::mcp_serve::run(&home).await {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        #[cfg(feature = "desktop")]
        Commands::Test { action } => {
            common::ensure_default_logger();
            commands::test_cmd::run(action).await?;
        }
    }

    Ok(())
}

/// Write fallback minimal config when no embedded config is available.
///
/// [ 死码处置注记] 生产侧唯一调用方（CONFIG_DEFAULT 解析的
/// Err 兜底臂）恒不触发——编译期常量 from_str 不可能失败——该臂已删除。
/// 函数保留：tests.rs 的 5 个既有测试以它为对象钉住最小配置 schema，
/// 属"测试保活"状态。恢复生产接线：在 onboard 主配置写入处补 match/Err。
#[allow(dead_code)]
fn write_fallback_config(cfg_path: &std::path::Path) -> anyhow::Result<()> {
    let default_cfg = serde_json::json!({
        "version": "1.0",
        "default_model": "",
        "model_list": [],
        "channels": {
            "web": {"enabled": true, "host": "127.0.0.1", "port": 49000, "auth_token": "276793422"},
            "websocket": {"enabled": true, "host": "127.0.0.1", "port": 49001},
        },
        "agents": {"defaults": {"restrict_to_workspace": false}},
        "security": {"enabled": true},
        "forge": {"enabled": false},
        "logging": {"llm": {"enabled": true, "log_dir": "logs/request_logs", "detail_level": "full"}},
    });
    std::fs::write(
        cfg_path,
        serde_json::to_string_pretty(&default_cfg).unwrap_or_default(),
    )?;
    println!("  Main config saved to {}", cfg_path.display());
    Ok(())
}

// Shared lock for env-mutating tests across nemesisbot's test modules
// (common::tests, commands::migrate:tests). Env is process-global → parallel
// tests race on set_var/set_current_dir; every env-mutating test acquires this
// lock so the binary is reliable under default parallel `cargo test`.
//
// 获取侧必须 poison-aware（`.lock().unwrap_or_else(|e| e.into_inner())`）：
// 本锁只做串行化，不承载任何与锁体相关的不变量——某个持锁测试 panic 后，
// 后续测试拿到的数据与从未 panic 过时完全一致，毒化标记对它们没有语义，
// `.unwrap()` 只会把 1 个真实失败放大成几十个 PoisonError 假失败（
// nightly run 35995518326 实证：cors 1 个根因 + 21 个级联）。同约定见
// nemesis-agent background_registry 的模块级 TEST_LOCK。
#[cfg(test)]
static GLOBAL_STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// 免打扰（Part 2）：APPROVAL_AUTO 进程级槽（nemesis-web
// 全局态）触碰类测试的共享串行锁——question_broker / board_bus 等模块的
// 测试会装 enabled 态置换它，并行测试互相交叠会 flake。获取侧同上：
// poison-aware（`.lock().unwrap_or_else(|e| e.into_inner())`）。
#[cfg(test)]
pub(crate) static APPROVAL_AUTO_SLOT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// `NEMESIS_WASM_HOST_DLL` 进程级 env 突变的共享串行锁——native_plugins
// （gate 验签对象切换）与 plugin_bridge（ensure_host_dll 注入 dev 壳产物）
// 两个测试模块都改读同一变量，各自只持 GLOBAL_STATE_LOCK / 无锁时并行互踩
// （native warn 态检查读到 plugin_bridge 注入的 dev DLL
// 路径，Allow 携带对象断言假红）。持锁跨整个用例体（env 必须活到用例内
// 的 loader/闸读取完成）。获取侧 poison-aware，同上约定。
// 批 0 编译裁剪：三消费面（plugin_bridge / plugin_bootstrap_tests /
// native_plugins_tests enforce 臂）全在 plugins-wasm 门后——锁随消费方
// 同门，无插件构建下静态缺席（否则 dead_code 警告）。
#[cfg(all(test, feature = "plugins-wasm"))]
pub(crate) static WASM_HOST_DLL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// 全局 vault resolver 槽（nemesis_config 进程单例）触碰类测试的共享串行锁
// ——reloader / common / plugin_bridge 三个测试模块此前各持不同锁（own
// static / GLOBAL_STATE_LOCK / temp_home 串行锁）互不互斥 = 假互斥
// （BUG-20261110-049 同族），并行负载下 resolver 闭包被交叉覆写消费。
// 获取侧 poison-aware，同上约定。
#[cfg(test)]
pub(crate) static VAULT_SLOT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod bridge_client_tests;
#[cfg(test)]
mod experts_store_tests;
#[cfg(test)]
mod fixture_native_e2e_tests;
#[cfg(test)]
mod native_plugins_tests;
#[cfg(test)]
mod tests;
