//! 看板域（域收敛批0 2026-12-11）：拆解/派发/评审/专家/Swarm/交付写回等看板域件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 看板项目档案 goal （master 侧）：执行档案落地回灌 + 超限出卡
/// （TransferSink on_landed/on_overlimit 回调入口）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod archive_ingest;

/// Swarm 资产 RPC 兜底通路（提供方侧）：asset.meta /
/// asset.chunk 两命令——跨网段 HTTP 不可达时消费方经集群 RPC 分块拉取。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod asset_rpc;

/// Swarm （资产拉取/发布执行者）：board_asset 工具（仅注册进 cluster
/// agent；自包含——只需 workspace 路径，fetch 纯 HTTP+sha256，publish 自开
/// store + 幂等密钥 + 读 gateway 落盘的 node url）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod asset_tool;

/// Swarm：master 侧 nb_bus 装配（board 信封协议 gateway glue；
/// 幂等/额度/裁决器/wake 下行/主持人裁决）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod bus;

/// 集群任务认领：board_claim 工具（仅注册进 cluster
/// agent；browse/claim 两臂，信封构造本地、RPC 复用 cluster_agent 共用件）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod claim_tool;

/// Swarm （主动发言通道）：board_discuss 工具（仅注册进 cluster
/// agent；信封/RPC 复用 cluster_agent 共用件）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod discuss_tool;

/// 评审取证自取（evidence-on-demand）：board_evidence_read 工具（仅注册进
/// 主 agent——评审链 EvidenceOnly/ReadOnly 白名单消费；档案根围栏只读）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod evidence_tool;

/// 看板标准有效性闸批 1：宿主执行环境探测（OnceLock 一次探测 + config
/// 现读开关）——planner/replan/派发/worker/评审全链路注入的单一事实源。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod host_env;

/// 全自动流转：board_issue 工具（仅注册进主 agent——「对 master 说
/// 一句话建单」入口；create 复用 WSAPI issue.create 解析，plan 复用
/// execute_plan_chain 四入口统一定义）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod issue_tool;

/// 项目编排框架（2026-12-11 编排框架批1）：一个项目类型 = 一个流程 = 一个
/// 实现 + 一个目录。trait + PlanGate + 编译期流程注册表 + 分派助手；流程
/// 目录只放本流程与别的流程不同的部分，相同部分一律调既有引擎不复制
/// ——独立的是编排，不是引擎。与 post_agent.rs 的
/// `board_orchestration_authority`（钩子家族权威闸）和连接器域
/// `flow::flow_engine`（按单剧本执行器）不是一回事，命名边界见模块文档头。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod orchestration;

/// 看板拆解链效果面（混源计划 B2.3 ④-d 自 web plan.rs 迁入：planner/AC
/// 起草/规格蒸馏 LLM 调用 + 覆盖模型解析 + 编排主体 execute_plan_chain +
/// spawn/恢复/续拆包装 + autopilot auto_plan 发车）。web WSAPI 臂经
/// effect_seams 三槽回调本模块（gateway 装配期安装）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod plan_effect;

/// 重规划器编排（四类触发点挂接 + LLM 起草 + assisted
/// 审批/autonomous 策略闸执行；建议≠授权；纯逻辑层在 nemesis_board::replan）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod replan;

pub(crate) mod dispatch;
/// Swarm：验收 agent 编排（in_review 批作业三态处置；触发挂
/// write_back in_review 路径，评审 LLM 走主 loop 后置装配桥）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod review;

/// 集群专业职能框架：验收链图像工件取回 + vision 评审（从交付/线程
/// 评论提取图像引用束 → 程序化取回 → base64 image part 进评审裸调用；
/// provider 走 default_slot 与主 loop 同源，降级按次回落文本评审）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod review_assets;

/// U-B（无人值守）：LLM 端点不可用恢复探针——封存期最小
/// completion 探测（TCP 通 ≠ LLM 活），解封边沿读中断档案逐单续做
/// （review→复评 / plan→续拆 / project→收口复评）；estop 优先级更高；
/// 数据面/闸在 nemesis-web board_unavailable（同源）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod unavailable;

/// 评审回复等待原语（等待事件化 2026-12-02）：board_wait 工具——本地
/// 派发 worker 的讨论发帖（post）+ 阻塞等回复（wait，事件唤醒 + 轮询
/// 兜底 + 预算超时诚实）。注册面：主 loop + 项目 loop（cluster worker
/// 不装——跨节点事件传导首批不做，内核单点 nemesis_board::wait）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod wait_tool;

/// 看板项目档案 goal：冲突硬解执行体（auto 档——AI 硬解→机械失败
/// 重派原 worker→离线三轮接触→换人；budget 保险丝打满回落 human 档）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod conflict_resolver;

/// 专家管理面 WSAPI 桥——ExpertsStore 到 nemesis-web ExpertsBridge trait
/// 的适配（ExpertFull → JSON 投影）；gateway 启动注入静态槽。
pub(crate) mod experts_bridge;

#[cfg(test)]
pub(crate) mod experts_bridge_tests;

/// 专家子代理资源层（experts）——workspace/experts/ 目录即注册表：
/// 每专家一个目录（EXPERT.md = TOML frontmatter + 系统提示词全文）+
/// 默认子代理改名元数据。scan-on-read 单一真相源；spawn 工具与
/// spawn 闭包经同一 ExpertsHandle 注入消费。
pub(crate) mod experts_store;

/// target="self" 单机本地执行器（网关装配面）：看板派发 target="self" 上
/// 总线直驱本机 AgentLoop，回复捕获→写回→评审触发镜像集群回调 Route 0。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod local_dispatch;

/// 外循环（交付发布 + unknown 对账）：交付分支推远端 +
/// 外部引用创建（协议由 flow 模板 PublishProtocol 声明，域剥离-02）
/// + 三分支状态机。门控与消费点同闸（board+security+connectors）——
/// 发布需要 connector 通路、vault 凭据、board 副本。
#[cfg(all(feature = "board", feature = "security", feature = "connectors"))]
pub(crate) mod publish;

/// d：评审结论 → 交付账本闭环——record_auto_decide 漏斗
/// 尾同步落 deliveries `review` 行 + auto_accept/redispatch 分支裁决 +
/// 项目档案自动导出 `dossier` 行。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) mod review_ledger;

#[cfg(test)]
pub(crate) mod experts_store_tests;
