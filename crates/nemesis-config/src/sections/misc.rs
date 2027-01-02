// ---------------------------------------------------------------------------
// 2026-11-05 机械拆分：本文件内容由 lib.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

// SEC-002 Debug 脱敏宏（BUG-20261111-068 定义；BUG-20261114-063 起向
// sections 兄弟模块开放——bridge 段凭据结构复用同一脱敏形态）。
use super::channels::impl_redacted_debug;

/// checkpoint gc 配置（`config.json` 的 `"checkpoint"` 段；M6 2026-10-27
/// 整改批次五）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CheckpointConfig {
    /// gc 参数（见 [`CheckpointGcConfig`]）。
    pub gc: CheckpointGcConfig,
}

/// checkpoint gc 参数。**默认关**：gc 删错 = 回退网失效，宁默认关、
/// 开关在用户手里（长任务开发建议显式开启）。git 影子形态走**重建式**
/// gc（新建临时对象集 → 完整性自检 → 原子换名 `objects/` 子树，不碰主仓
/// `.git/objects`、不区分 loose/pack）；JSON 形态窗口外 turn-N.json 直删。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CheckpointGcConfig {
    /// 总闸（false 默认：gc 全路径零触碰）。
    pub enabled: bool,
    /// 按 turn 序号保留最近 N 个（0 = 关闭该维）。默认 200。
    pub keep_turns: usize,
    /// 按时间保留最近 N 天（0 = 关闭该维）。默认 7。
    pub keep_days: u64,
}

impl Default for CheckpointGcConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            keep_turns: 200,
            keep_days: 7,
        }
    }
}

/// 紫微系统配置（`config.json` 的 `"ziwei"` 段；总控 §9.1）。
///
/// `enabled` 默认 false：总闸关 = WSAPI 全拒 + CLI 子命令诚实报未启用 +
/// payload 嵌入字节不落盘（feature 关则三 crate 连同 payload 整体不编译）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ZiweiConfig {
    /// 总闸（false 默认：全部命令诚实拒绝）。
    pub enabled: bool,
    /// exe 路径/sha256 白名单；空 = 仅配置期可附加（使用期附加全弹卡）。
    /// **已知未接线**（BUG-20261218-011 横扫发现：全仓零消费，白名单语义
    /// 未实现；保留键位待用户裁决实现或删键——先例 security.rs 死键恢复区）。
    #[serde(default)]
    pub allowed_targets: Vec<String>,
    /// payload DLL 落位目录（None = `<workspace>/tools/ziwei/`，bot 内嵌
    /// 落盘——决议 9）。
    #[serde(default)]
    pub payload_dir: Option<String>,
    /// 同时附加的会话上限。
    pub max_sessions: u32,
    /// 配置期快照保留天数（决议 3）。
    pub snapshots_ttl_days: u32,
    /// 使用期数据回流保留天数（对齐 uploads 惯例）。
    pub runs_ttl_days: u32,
}

impl Default for ZiweiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            allowed_targets: Vec::new(),
            payload_dir: None,
            max_sessions: 4,
            snapshots_ttl_days: 30,
            runs_ttl_days: 7,
        }
    }
}

/// connector 注册表配置（`config.json` 的 `connectors` 段；`#[serde(default)]`
/// 每字段全可省——老 config.json 零迁移）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConnectorsConfig {
    /// 总闸（false = connector_find/connector_invoke 两工具不上供给面）。
    pub enabled: bool,
    /// per-connector 每小时执行上限（0=限频关闭）。
    pub max_ops_per_hour: u32,
    /// 资金类限额（None = 全 0 = fail-closed 拒绝所有资金 op）。
    #[serde(default)]
    pub finance: Option<ConnectorsFinanceConfig>,
    /// 远程执行面总闸（集群 E1：worker 节点是否接受 master 经 RPC 派发的
    /// `connector_invoke`；false = worker 侧 handler 诚实拒绝。缺省 true）。
    /// 凭据铁律不变：派发载荷只含 op+args，凭据永不上 RPC 线——worker 用
    /// 自己的 vault 解锁。
    #[serde(default = "default_remote_invoke_enabled")]
    pub remote_invoke_enabled: bool,
    /// 信任总闸：true = unsigned connector 一律拒执行（trust_blocked
    /// 诚实凭条）；false（缺省）= 只在审批卡加警示行，不拦截——本地自签
    /// 开发场景合法，拦截是用户显式选择。
    #[serde(default)]
    pub require_signed: bool,
    /// script 绑定全局配置（None = 全缺省：default_timeout_secs 60）。
    #[serde(default)]
    pub script: Option<ConnectorsScriptConfig>,
}

fn default_remote_invoke_enabled() -> bool {
    true
}

impl ConnectorsConfig {
    /// script 绑定全局缺省超时秒数（op 级 timeout_secs 可覆盖；**0 = 拒绝
    /// 所有 script op**——防误配无限挂；上限 600 与 exec 工具闸对齐）。
    pub fn script_timeout_secs(&self) -> u64 {
        self.script
            .as_ref()
            .map(|s| s.default_timeout_secs)
            .unwrap_or(60)
    }
}

impl Default for ConnectorsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_ops_per_hour: 0,
            finance: None,
            remote_invoke_enabled: true,
            require_signed: false,
            script: None,
        }
    }
}

/// script 绑定全局配置（2026-10-19）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConnectorsScriptConfig {
    /// 全局缺省超时秒数（0 = 拒绝所有 script op）。
    pub default_timeout_secs: u64,
}

impl Default for ConnectorsScriptConfig {
    fn default() -> Self {
        Self {
            default_timeout_secs: 60,
        }
    }
}

/// 资金类限额（fail-closed：0 = 拒绝所有——不设限 = 不成交）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConnectorsFinanceConfig {
    /// 单笔数量上限（0 = 拒绝所有资金 op）。
    pub max_order_qty: f64,
    /// 日累计笔数上限（0 = 拒绝所有资金 op；UTC 自然日滚转）。
    pub max_orders_per_day: u32,
}

impl Default for ConnectorsFinanceConfig {
    fn default() -> Self {
        Self {
            max_order_qty: 0.0,
            max_orders_per_day: 0,
        }
    }
}

/// 皮肤子系统策略（`config.json` 的 `ui.skins` 段；`#[serde(default)]`
/// 每字段全可省——老 config.json 零迁移）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SkinsPolicy {
    /// true = 「设为默认观感」（WSAPI `skins.set_active`）拒绝非 verified
    /// 皮肤包。闸在**信任决策点**——数据面（active.css / app 分发）不拦，
    /// 签名仍是徽标而非加载闸（定案），这里只约束「把哪个包设为默认」
    /// 这一个动作。默认 false（未签名皮肤照常可用）。
    pub require_signed: bool,
    /// true = 皮肤脚本载荷（manifest `script`）可经 `/skins/active/script`
    /// 分发。**脚本能力总闸**（默认 false）：关 = 端点 403，脚本不进前端。
    /// 开 ≠ 免许可——每个带脚本包首次激活仍需用户逐包同意（consent 卡，
    /// `skins.script_consent` 记账）。签名状态照旧只是徽标（同意卡展示
    /// ⚠/🚫 但不拦截）。
    pub allow_scripts: bool,
}

/// Dashboard 前端表现配置（`config.json` 的 `ui` 段）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UiConfig {
    /// 激活皮肤 id。`"default"`（默认）/ 空 = 不启用任何 `.nbskin`（内置
    /// static 皮肤原样）；其余值 = 服务端从 exe 同级 `skins/<id>.nbskin`
    /// 加载并在 `/skins/active.css` 提供 CSS（前端注入后打
    /// `<html data-skin="<id>">`）。Dashboard 设置页「皮肤」tab 写回此处。
    #[serde(default = "default_ui_skin")]
    pub skin: String,
    /// 皮肤子系统策略段（require_signed 后手开关等）。
    #[serde(default)]
    pub skins: SkinsPolicy,
}

fn default_ui_skin() -> String {
    "default".to_string()
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            skin: "default".to_string(),
            skins: SkinsPolicy::default(),
        }
    }
}

/// 反向桥配置（`config.json` 的 `bridge` 段；`#[serde(default)]` 每字段全可省）。
/// 分服务端/客户端两侧：服务端 = 中继接入门（`--relay` 与正常启动共用）；
/// 客户端 = 本机作为桥设备连远端中继服务端（goal：节点显示名 + 反向桥）。
// derive(Debug) 保留：本结构无凭据专字段，Debug 递归进 server/client 走
// 下方脱敏 impl（BUG-20261114-063）——容器层 derive 安全。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BridgeConfig {
    /// 服务端角色配置（`/bridge` 接入门）。
    pub server: BridgeServerConfig,
    /// 客户端角色配置（桥出站连接）。
    pub client: BridgeClientConfig,
}

/// 服务端接入门配置。
// SEC-002 Debug 脱敏（BUG-20261114-063）：token = 预共享钥匙的服务端半把，
// derive(Debug) 会把明文带进 Debug/panic/错误上下文（Config 顶层
// derive(Debug) 递归面）——走 impl_redacted_debug! 宏（BUG-20261111-068
// 同款纪律）。
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BridgeServerConfig {
    /// 接入门 ws token（预共享钥匙的服务端半把；与桥客户端 `client.token`
    /// 同值——同一把钥匙的两端各自配置、永不交换、hello 帧校验、不走 URL
    /// query）。**空 = 接入门不开放**（fail-closed：不挂 /bridge 等桥路由）；
    /// `--relay` 启动时此处为空 → 拒绝启动并提示。
    pub token: String,
}

/// 客户端（桥设备）配置。
// SEC-002 Debug 脱敏（BUG-20261114-063）：token（接入门钥匙）+
// access_token（面板访问密码，只存本机）同脱敏面。
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BridgeClientConfig {
    /// 客户端总开关（false = 零行为变化，不连中继）。
    pub enabled: bool,
    /// 中继服务端地址（如 `ws://vps.example.com:60600`；客户端自动拼
    /// `/bridge` 路径）。
    pub relay_url: String,
    /// 接入门 token（与远端服务端 `server.token` 同值）。
    pub token: String,
    /// 面板访问密码（**只存本机**，服务端零存储——VPS 被拿下也翻不出任何
    /// 设备密码；远程面板访问经 access_check 帧由本机比对哈希）。空 =
    /// 拒绝所有远程面板访问（fail-closed）。本地直连面板不受影响（两回事）。
    pub access_token: String,
}

impl_redacted_debug!(BridgeServerConfig { plain { } secret { token } });
impl_redacted_debug!(BridgeClientConfig {
    plain { enabled, relay_url }
    secret { token, access_token }
});

/// PTY 内嵌终端配置（`config.json` 的 `terminal` 段；L8。交互 shell 无法
/// 逐命令审批——默认关闭，启用即接受「dashboard 登录用户=shell 信任级」
/// +全 I/O 审计 `<workspace>/logs/terminal/`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TerminalConfig {
    /// 终端总开关（默认 false；启用还需 `terminal` cargo feature 在场）。
    pub enabled: bool,
    /// 并发 PTY 会话上限（满员拒绝新连接；默认 4）。
    pub max_sessions: u32,
    /// shell 覆盖（None=Windows powershell / Unix $SHELL >/bin/sh）。
    pub shell: Option<String>,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_sessions: 4,
            shell: None,
        }
    }
}

/// 会话错误记录框架（v1 记录地基，`config.json` 的 `session_error` 段；
/// 2026-11-25。纯追加旁路：episode 四元组（事件/sid/请求/应答）落
/// `<workspace>/logs/session_errors/YYYY-MM-DD.jsonl`，现有恢复流程零
/// 改动，规则引擎与【会话事件】页面后续另行计划）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SessionErrorConfig {
    /// 记录开关（默认 true；false = 零成本旁路，连请求快照 clone 都不做）。
    /// 装配期读取（gateway/run/acp 三入口 init），改动需重启。
    pub recording: bool,
}

impl Default for SessionErrorConfig {
    fn default() -> Self {
        Self { recording: true }
    }
}

/// 浏览器接管配置段（`config.json` 的 `browser` 段；2026-11-15
/// 浏览器接管框架。消费方 = gateway prefs_getter（每次 spawn 现读）+
/// Dashboard 设置页（config.get/set_field 读写）。typed 字段化是硬要求：
/// `config.set_field` 的 typed round-trip 校验会丢弃非建模键（plugins
/// 段同款教训）——不建模则设置页保存 kind/executable 恒报
/// 「unknown config field」，spawn 永远走 auto。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BrowserConfig {
    /// 浏览器选择：`auto`（缺省——Chrome 检出即偏好 > 平台保底
    /// Edge/Chromium）/ edge / chrome / brave / vivaldi / chromium /
    /// custom（配 executable）。值域解释单一真相源在
    /// nemesis-browser `resolve_browser`。
    pub kind: String,
    /// 自定义可执行文件路径（非空 = 最高优先，覆盖 kind）。
    pub executable: String,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            kind: "auto".to_string(),
            executable: String::new(),
        }
    }
}

/// 目标系统配置段（`config.json` 的 `goals` 段；2026-11-17 目标系统。
/// None = 全默认——allow_agent_disable=true。typed 字段化是硬要求：
/// `config.set_field` 的 typed round-trip 校验会丢弃非建模键（plugins/
/// browser 段同款教训）——不建模则设置页保存恒报 unknown config field。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GoalsConfig {
    /// agent 可否 disable **人创建**的 goal（全局开关，默认允许；关闭后
    /// agent disable 人建 goal 恒拒）。agent 自建 goal 不受此闸。
    pub allow_agent_disable: bool,
}

impl Default for GoalsConfig {
    fn default() -> Self {
        Self {
            allow_agent_disable: true,
        }
    }
}

/// workflow 引擎运行期参数（`config.json` 的 `workflow` 段；A 批批 4。
/// None = 全默认——墙钟保险丝 3600s）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WorkflowRuntimeConfig {
    /// 墙钟保险丝：workflow 执行超过该秒数即取消（调度器按取消路径收口，
    /// 执行落 Failed + 原因注记，区别于用户取消的 Cancelled）。`0 = 关`。默认 3600。
    pub wall_clock_budget_secs: u64,
}

impl Default for WorkflowRuntimeConfig {
    fn default() -> Self {
        Self {
            wall_clock_budget_secs: 3600,
        }
    }
}

/// 日志族 TTL 清扫（`config.json` 的 `logs` 段；M7/M8 统一清扫器，
/// 2026-10-27 整改批次三；2026-11-06 三轮横扫补 gateway/cluster_logs/eval、
/// capture/dreaming/calibration/deliveries 与 heartbeat/ziwei/
/// exec_checkpoints 十族；2026-11-24 自学习留痕补 forge_learn 第十七族；
/// 2026-12-07 国标巡检台账补 content_safety_patrol 第十八族；2026-12-09
/// 事件载荷记录账本补 events 第十九族；2026-12-19 安全报告三族补齐
/// security_baseline/behavior_baseline/security_alerts（BUG-20261219-011：
/// 12-05 W3/W5 同批生的 content_safety_patrol 进了族表，此三族漏——
/// behavior_baseline 缺省 enabled+1h 节奏是全产品最高频报告族）。
/// 每族 = 保留天数，`0 = 该族关闭清扫`；缺键 = 全默认。清扫器（nemesisbot
/// logs_sweeper）启动扫一次 + 每 6h 一拍，每族每拍限量 200 件防 IO 尖峰。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LogsTtlConfig {
    /// 对话历史 JSONL（`logs/session_logs/`，含 .meta.json sidecar 配对
    /// 同删）。默认 30。
    pub session_logs: u64,
    /// 轮次边界事件 sidecar（`logs/boundary/`）。默认 30。
    pub boundary: u64,
    /// 主 Agent LLM 请求日志会话目录（`logs/request_logs/{ts}_{rand}/`）。
    /// 默认 14。
    pub request_logs: u64,
    /// PTY 终端全 I/O 审计（`logs/terminal/`，**含回显密码**，敏感面最短）。
    /// 默认 7。
    pub terminal: u64,
    /// 对话账本（`logs/event_ledger/`；**删除条件 = 超龄且末行
    /// op==append**——truncate/fork 行携带 chat_log 的唯一旁证正文，
    /// 末行非 append 保留）。默认 30。
    pub event_ledger: u64,
    /// 会话回收站（`logs/trash/sessions/`，整目录清扫，目录 mtime ≈ 删除
    /// 时刻）。默认 **90**（拍板①：30 天太短）。
    pub trash: u64,
    /// 网关每日滚动日志（`logs/gateway/{prefix}.YYYY-MM-DD`；
    /// tracing-appender 只建不删）。默认 14。
    pub gateway: u64,
    /// 集群请求日志（`logs/cluster_logs/{device}/{ts_ms}_{task}/`，
    /// **双层**：TTL 锚在任务目录层——设备目录 mtime 随新任务入站刷新，
    /// 按设备龄删永远杀不掉活跃设备的旧任务；任务清空后的设备空壳一并
    /// 摘除）。默认 14。
    pub cluster_logs: u64,
    /// eval 沙盒安全评估报告目录（`logs/eval/{ts}_{slug}/`，7 件套 +
    /// assessment.json 整目录删）。默认 30。
    pub eval: u64,
    /// 失败诊断捕获（`logs/capture/{session}/{ts}_{signal}/`，**双层**：
    /// TTL 锚在信号目录层，同 cluster_logs 语义；session 目录 mtime 随新
    /// 捕获刷新）。默认 30。
    pub capture: u64,
    /// dreaming sweep 报告（`logs/dreaming/sweep_{ts}.json` 平铺文件，
    /// cron 驱动 opt-in）。默认 30。
    pub dreaming: u64,
    /// 安全校准报告目录（`logs/calibration/{ts}/`，report.json+report.md
    /// 整目录删）。默认 30。
    pub calibration: u64,
    /// worker 交付 patch 留底（`logs/deliveries/{task_id}.patch` 平铺
    /// 文件；只写不读——wire JSON 已上行，A 端 deliveries 表自包含）。
    /// 默认 30。
    pub deliveries: u64,
    /// 心跳日志（`logs/heartbeat.log` 平铺单文件，逐写开合
    /// `create(true)+append(true)`，删后写方自重建）。默认 30。
    pub heartbeat: u64,
    /// ziwei 诊断产物（三根混合：`logs/ziwei/notify.jsonl` 单文件 +
    /// `reports/ziwei-verify/{profile}/`、`reports/ziwei-recover/{profile}/`
    /// 两棵 profile 报告目录树；`reports/{dest}` 用户点名输出不在射程）。
    /// 默认 30。
    pub ziwei: u64,
    /// 执行体检查点崩溃孤儿（`logs/exec_checkpoints/{task_id}.git`；
    /// 正常路径全有 cleanup，仅崩溃窗口残留，短闸快清）。默认 1。
    pub exec_checkpoints: u64,
    /// 学习对话留痕目录（`forge/learn/{ts}_{trigger}/`，transcript.md +
    /// outcome.json 整目录删；**不在 logs/ 根下**——写端 forge.rs 的
    /// trace_dir 落 forge 域，清扫端按写端形态进族）。默认 30。
    pub forge_learn: u64,
    /// 内容安全巡检台账（`logs/content_safety_patrol/{UTC 秒级 ts}.json`
    /// 平铺报告文件族，逐份巡检报告整文件删）。默认 30。
    pub content_safety_patrol: u64,
    /// 事件载荷记录账本（`logs/events/{rule_id}/{ts_ms}_{seq}.json`，
    /// **目录族**：TTL 锚在规则目录层——规则目录 mtime 随新记录写入刷新，
    /// 活跃规则保命、冷规则整目录清；record.rs 自身还有 keep-last-100
    /// rolling 上限，两层是独立护栏）。默认 30。
    pub events: u64,
    /// 环境基线核查报告（`logs/security_baseline/{ts}.json` 平铺文件族，
    /// gateway 启动 + 周期缺省 24h 各落一份）。默认 30。
    pub security_baseline: u64,
    /// AEBA 行为基线报告（`logs/behavior_baseline/{ts}.json` 平铺文件族，
    /// 周期缺省 1h 且 enabled 缺省 true——全产品最高频报告族）。默认 30。
    pub behavior_baseline: u64,
    /// 安全告警 jsonl（`logs/security_alerts/{date}.jsonl` 按日轮转，
    /// #60 态势页消费面；权威台账是 Merkle 审计链，不受本族清扫）。
    /// 默认 30。
    pub security_alerts: u64,
    /// 会话 home 树 TTL（v3 批次 5 / C18：锚 meta 命中的会话生命周期归
    /// 本键管——树新鲜（树目录 + 顶层条目 mtime 最大值在 TTL 内）= 整会
    /// 话保命；树死亡 = 整树 + 锚 meta + 平面 jsonl 残留一并进回收站（可
    /// 恢复），不走平面删除。cluster worker 会话除外（见
    /// `session_tree_cluster`）。默认 30；0 = 锚会话永不自动清。
    pub session_tree: u64,
    /// cluster worker 会话树 TTL（C18 族级分流：worker 会话是任务态数据，
    /// 生命周期短于对话族，短闸快清；进站路径同 `session_tree`）。默认
    /// 7；0 = 该族永不自动清。
    pub session_tree_cluster: u64,
    /// 看板项目会话树 TTL（home_type=`board`；2026-12-01 看板项目会话化
    /// 改造 D2：项目 home 是长期过程资产——LLM 轮报文/spill/档案全量收拢
    /// 点，项目生命周期由看板状态机管不由日志 TTL 管，**默认 0 = 永不
    /// 自动清**；显式设 N = 树 N 天不活动整树进回收站，进站路径同
    /// `session_tree`）。
    pub session_tree_board: u64,
}

impl Default for LogsTtlConfig {
    fn default() -> Self {
        Self {
            session_logs: 30,
            boundary: 30,
            request_logs: 14,
            terminal: 7,
            event_ledger: 30,
            trash: 90,
            gateway: 14,
            cluster_logs: 14,
            eval: 30,
            capture: 30,
            dreaming: 30,
            calibration: 30,
            deliveries: 30,
            heartbeat: 30,
            ziwei: 30,
            exec_checkpoints: 1,
            forge_learn: 30,
            content_safety_patrol: 30,
            events: 30,
            security_baseline: 30,
            behavior_baseline: 30,
            security_alerts: 30,
            session_tree: 30,
            session_tree_cluster: 7,
            session_tree_board: 0,
        }
    }
}

/// 项目注册表参数（`config.json` 的 `projects` 段；L6++ Phase 1。
/// `#[serde(default)]` 每字段全可省）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProjectsConfig {
    /// 项目数上限（每项目 = 一个常驻 AgentLoop，上限即可预期的资源面；
    /// 默认 4。`config set_field projects.max` 经 typed round-trip 自动可用）。
    pub max: usize,
    /// （2026-10-13） **未受信**项目（注册表条目 `instructions_trusted:
    /// false`，`projects.trust` 翻转）的工作区指令处理策略——`""`/`annotate`
    /// = 注入但前置不可信来源横幅（缺省）；`isolated` = 整段跳过；未知值
    /// lenient 按 annotate 处理 + warn。受信条目恒 verbatim 注入（逐项目
    /// 显式信任是用户最具体的意图，全局策略不降级它）。空串不序列化
    /// （`skip_serializing_if`）——缺省态 typed 保存字节零变化（role 先例）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instruction_trust: String,
    /// （2026-11-19） 目录消失的孤儿项目组老化 TTL 秒数。
    /// 启动装配 sweep：目录缺失超 TTL 的注册表条目自动解除分组（与手动
    /// 移除同语义——会话数据零删除，重新注册可重新收编）；目录恢复 =
    /// missing_since 清除（判定基于目录存在性，非一次性快照）。默认
    /// 604800（7 天）；**0 = 关闭老化**（外置盘长期离线等场景）。
    #[serde(default = "default_projects_orphan_ttl_secs")]
    pub orphan_ttl_secs: u64,
}

fn default_projects_orphan_ttl_secs() -> u64 {
    7 * 24 * 3600
}

impl Default for ProjectsConfig {
    fn default() -> Self {
        Self {
            max: 4,
            instruction_trust: String::new(),
            orphan_ttl_secs: default_projects_orphan_ttl_secs(),
        }
    }
}

/// 全局用量配额（`usage.budget`；各维 0 = 关，显式 0 恒关）。
///
/// 语义解析单一真相源在 [`crate::resolve_usage_budget`]。**缺省口径按
/// 安全档位**（BUG-20261215-017 doc 契约修正）：basic/off 四维全关；
/// standard/strict token 维档位默认 2M/20M（`SecurityLevel` 档位缺省表
/// 的烧钱护栏），费用维恒显式配置才生效。本 typed 段的 serde default
/// = 0（零消费的声明面——运行期闸只吃 raw-JSON 解析，不存在「typed
/// 字段与 raw 共用缺省表」的通路）。达限行为：`mode="reject"`（默认）=
/// 每轮 LLM 调用前顶检终局停车（诚实报错文案）；`mode="warn"` = 只
/// WARN 告警不阻断。token 口径 = **完整输入 + output**（prompt +
/// cache_creation + cache_read + output——与账本聚合
/// `aggregate_usage_since` 同源的列直和）；费用口径 = 账本折算 USD。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UsageBudgetConfig {
    /// 日 token 上限（input+output 合计；0 = 关，默认）。
    pub daily_token_limit: u64,
    /// 月 token 上限（自然月；0 = 关，默认）。
    pub monthly_token_limit: u64,
    /// 日费用上限（USD；0.0 = 关，默认）。
    pub daily_cost_limit_usd: f64,
    /// 月费用上限（USD；0.0 = 关，默认）。
    pub monthly_cost_limit_usd: f64,
    /// 达限行为：`"reject"`（默认，终局停车）| `"warn"`（只告警）。
    pub mode: String,
}

impl Default for UsageBudgetConfig {
    fn default() -> Self {
        Self {
            daily_token_limit: 0,
            monthly_token_limit: 0,
            daily_cost_limit_usd: 0.0,
            monthly_cost_limit_usd: 0.0,
            mode: DEFAULT_BUDGET_MODE.to_string(),
        }
    }
}

/// 使用统计保留策略（`config.json` 的 `usage` 段；`#[serde(default)]`
/// 每字段全可省）。gateway 周期任务（启动 + 每 6h）对 request_logs 执行
/// retention sweep：到期行 rollup 进 daily_rollups 后删除；条数超限按
/// 最旧优先直接裁。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UsageConfig {
    /// 明细行保留天数（0 = 不按天清理，只 rollup？——0 视为「永不按天
    /// 清理」；默认 30）。rollup 聚合不受此值影响：到期行先聚合再删。
    pub retention_days: i64,
    /// 明细行条数上限（0 = 无上限；默认 500_000）。超出按 created_at
    /// 最旧优先直接删除。
    pub max_rows: i64,
    /// 全局用量配额（缺省口径按安全档位——见 [`UsageBudgetConfig`] doc
    /// 与 `resolve_usage_budget`；本 typed 段 serde default = 0）。
    pub budget: UsageBudgetConfig,
}

impl Default for UsageConfig {
    fn default() -> Self {
        Self {
            retention_days: 30,
            max_rows: 500_000,
            budget: UsageBudgetConfig::default(),
        }
    }
}

/// 资产盘点段（W1 #11+#6–10 AI-BOM；`config.json` 的 `assets` 段；
/// None = 全默认）。typed 字段化防 set_field round-trip 丢键（plugins/
/// browser 段同款教训）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AssetsConfig {
    /// inventory 快照（`<workspace>/logs/assets/inventory.json`）周期
    /// 刷新间隔秒。gateway 启动即刷一次，此后每 interval 刷一次；
    /// 0 = 只在启动时刷一次。默认 300（skills 安装另有事件即刷钩）。
    #[serde(default = "default_assets_inventory_refresh_secs")]
    pub inventory_refresh_secs: u64,
}

fn default_assets_inventory_refresh_secs() -> u64 {
    300
}

impl Default for AssetsConfig {
    fn default() -> Self {
        Self {
            inventory_refresh_secs: default_assets_inventory_refresh_secs(),
        }
    }
}

/// cron 调度器段（`config.json` 的 `cron` 段；None = 全默认——停机补跑
/// 宽限 300s）。typed 字段化防 set_field round-trip 丢键（plugins/browser
/// 段同款纪律）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CronConfig {
    /// 停机补跑宽限窗秒：持久化 next_run 过点时长 ≤ 此窗 → 重启后补跑
    /// 一次（多拍合一）；超窗不补；0 = 关闭补跑。None = 内置默认 300。
    #[serde(default)]
    pub misfire_grace_secs: Option<u64>,
}

/// Debug/diagnostic switches. Currently only `capture` — the failure-triggered
/// diagnostic capture sink for the intermittent "context error → session
/// corruption → LLM no-response" bug. Capture writes only on failure signals,
/// so the happy path has zero disk overhead; it defaults to enabled.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DebugConfig {
    #[serde(default)]
    pub capture: CaptureConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureConfig {
    /// Enable failure-triggered diagnostic capture (writes to
    /// `logs/capture/{session_key}/{ts}_{signal}/` only when a failure signal
    /// fires — LLM retry exhausted / context overflow / session overwrite /
    /// agent error funnel).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

// ============================================================================
// Agents Config
// ============================================================================
/// 健康监测旗标（`config.json` 的 `health` 段；M2，2026-10-27 整改批次一）。
/// None = 全默认——磁盘水位监测开（warn 5GB / critical 1GB / 60s）。
/// critical 臂只升级告警面（SSE `system-alert` + `/ready` 降级），**不做
/// 自动 estop**（防误伤）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HealthFlagConfig {
    /// 磁盘水位监测（workspace 所在卷剩余空间）。
    pub disk_watermark: DiskWatermarkConfig,
}

/// `health.disk_watermark`：workspace 所在卷剩余空间监测参数。字段全可省。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DiskWatermarkConfig {
    /// 总开关（默认开——「快满了」可见是 M2 的最小代价最大收益项）。
    pub enabled: bool,
    /// warn 阈值（GB；低于此值升 warn 告警）。
    pub warn_gb: u64,
    /// critical 阈值（GB；低于此值升 critical——回退网/历史落盘即将失效）。
    pub critical_gb: u64,
    /// 监测周期秒数（默认 60；0 视作缺省防呆，与 format_on_save 同口径）。
    pub interval_secs: u64,
}

/// 磁盘水位监测周期缺省秒数（serde 缺省 / Default / 0 防呆共用）。
pub fn default_disk_watermark_interval_secs() -> u64 {
    60
}

impl Default for DiskWatermarkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            warn_gb: 5,
            critical_gb: 1,
            interval_secs: default_disk_watermark_interval_secs(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_heartbeat_interval_minutes")]
    pub interval: i64,
}

impl Default for HeartbeatConfig {
    /// 手写而非 derive（serde 双路径纪律，WebChannelConfig 同款——
    /// BUG-20261031-226）：`heartbeat` 顶层键整段缺席时 serde 走结构体
    /// `Default::default()`，字段级缺省函数不经过。derive 的
    /// {enabled:false, interval:0} 与字段级缺省/出厂模板/default_config()
    /// 的 {true, 30} 相反——migrate 骨架（openclaw_config.rs 无 heartbeat
    /// 段）与手精简 config 的心跳服务被静默关闭（bot_service.rs 装配闸
    /// 直接读 enabled）。两条构造路径必须收敛同值。
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_heartbeat_interval_minutes(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevicesConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub monitor_usb: bool,
}

impl Default for DevicesConfig {
    /// 手写收敛（BUG-20261031-226 同批）：`monitor_usb` 字段级缺省 true，
    /// derive 给 false——devices 服务缺省关使分歧暂不可达，但用户经
    /// Dashboard 开启 enabled 保存的是内存结构体（缺席键场景=derive 值），
    /// monitor_usb:false 会落盘，与模板 monitor_usb:true 相反。
    fn default() -> Self {
        Self {
            enabled: false,
            monitor_usb: true,
        }
    }
}
/// 聊天面扫描方向配置（`security.chat_scan`；字段全可省——`#[serde(default)]`
/// 段级 + 手写 Default 双路径同向，BUG-20261031-226 纪律）。
///
/// 语义单一真相源在 [`crate::resolve_chat_scan`]（raw-JSON 解析与 typed 字段共用
/// 同一张缺省/合法值表）；缺省 inbound=`"log"`（只观测不阻断，防误报——用户是
/// 受信主体）、outbound=`"redact"`（出站红线：High/Medium 置信凭据命中即遮蔽，
/// 低置信维持观测）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ChatScanConfig {
    /// 入站扫描模式：`"log"`（默认）| `"off"`。
    pub inbound: String,
    /// 出站扫描模式：`"redact"`（默认）| `"log"` | `"off"`。
    pub outbound: String,
}

impl Default for ChatScanConfig {
    fn default() -> Self {
        Self {
            inbound: DEFAULT_CHAT_SCAN_INBOUND.to_string(),
            outbound: DEFAULT_CHAT_SCAN_OUTBOUND.to_string(),
        }
    }
}

/// 网关流控（`security.rate_limit`；默认关——开启后对 REST `/api/*`
/// 面做按 token 的令牌桶限流 + 每凭据并发流上限，超限 429）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RateLimitConfig {
    /// 总开关（默认 false = 零行为变化）。
    pub enabled: bool,
    /// 每凭据稳态速率（请求/秒；缺省 20）。
    pub qps: u32,
    /// 每凭据桶容量（突发配额；缺省 40）。
    pub burst: u32,
    /// 每凭据并发 `/api/chat/stream` 上限（缺省 4；0 = 不限并发只限 QPS）。
    pub max_concurrent_streams: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            qps: DEFAULT_RATE_LIMIT_QPS,
            burst: DEFAULT_RATE_LIMIT_BURST,
            max_concurrent_streams: DEFAULT_RATE_LIMIT_MAX_CONCURRENT_STREAMS,
        }
    }
}

impl RateLimitConfig {
    /// 运行参数投影（钳制逻辑单一真相源，#25）：qps/burst 钳下界 1
    /// （显式 0 按 1 生效——刻意**不**回落缺省 20/40：0 的最近意图是
    /// 「关到最小流量」，回落缺省反而放大误配流量；下界 1 防 0 把
    /// 网关整体关死）；`max_concurrent_streams` 0 = 不限并发只限 QPS
    /// （有语义，透传）。raw-JSON 解析（[`crate::resolve_rate_limit`]）
    /// 与 typed 直读共用本投影。
    pub fn settings(&self) -> crate::RateLimitSettings {
        crate::RateLimitSettings {
            enabled: self.enabled,
            qps: self.qps.max(1),
            burst: self.burst.max(1),
            max_concurrent_streams: self.max_concurrent_streams,
        }
    }
}

/// 安全 8 层总开关段（`config.json` 的 `security` 段）。
///
/// `enabled` 缺省 true（BUG-20261109-035 收敛）：消费点全部
/// `unwrap_or(true)`（段整体缺席 = 开，gateway tests 钉死该方向）；
/// serde/Default 曾缺省 false——「段在键缺 = 关」与「段缺席 = 开」
/// 方向相反，手精简 config 会静默旁路安全 8 层（fail-open）。出厂
/// default_config() / config.default.json 显式 false 不受缺省影响
/// （BUG-20261031-226 monitor_usb 同族先例）。
///
/// 安全图谱地基批（2026-11-19）新增三键：`chat_scan`（#26 聊天面
/// 扫描方向）、`untrusted_wrap`（不可信内容包裹，默认开）、
/// `result_scan`（工具结果注入扫描，`"note"` 默认 / `"off"`）。
/// 语义解析单一真相源在 lib.rs 的 `resolve_chat_scan` /
/// `resolve_untrusted_wrap` / `resolve_result_scan`（raw-JSON 与 typed
/// 字段共用同一缺省表）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityFlagConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 安全分级：`"basic"`（缺省）/ `"standard"` / `"strict"` / `"off"`。
    /// 档位是各开关缺席缺省的查表起点，显式键优先于档位；**唯一例外 =
    /// off 档主闸恒关**（`enabled` 键不参与裁决，防 typed 物化地雷，
    /// resolve_security_enabled_raw）。非法值在装配面 WARN
    /// （resolve_security_level_checked）。
    #[serde(default = "default_security_level")]
    pub level: String,
    /// 聊天面扫描（入站 log-only / 出站 redact 缺省）。
    #[serde(default)]
    pub chat_scan: ChatScanConfig,
    /// 不可信内容包裹（web_fetch/web_search/mcp_*/cluster_rpc 结果
    /// `<untrusted_content>` 包裹 + 边界声明注入；默认开）。
    #[serde(default = "default_true")]
    pub untrusted_wrap: bool,
    /// 工具结果注入扫描模式：`"note"`（默认，high/critical 命中追加
    /// 诚实尾注）/ `"off"`。
    #[serde(default = "default_result_scan_mode")]
    pub result_scan: String,
    /// 网关流控（默认关）。
    #[serde(default)]
    pub rate_limit: RateLimitConfig,
    /// 安全事件流（批一 2026-11-20）：告警出口/规则/防风暴参数。
    /// None = 全默认（enabled=true、无 webhook、内置「critical 级全量
    /// 告警」规则、cooldown 60s、budget 20/min）。见 [`SecurityAlertsConfig`]。
    #[serde(default)]
    pub alerts: Option<SecurityAlertsConfig>,
    /// 处置联动（批二）：高危事件窗口 → 四自动处置动作。None =
    /// 全默认（**enabled=false——自动处置有误伤面，保守起步**）。见
    /// [`SecurityResponseConfig`]。
    #[serde(default)]
    pub response: Option<SecurityResponseConfig>,
    /// 环境基线核查（批二）：OS/敏感文件 ACL/声明端口/外部依赖
    /// 版本线/沙盒健康度五族检查。None = 全默认（enabled=true、间隔 24h
    /// ——观测面默认开）。见 [`BaselineConfig`]。
    #[serde(default)]
    pub baseline: Option<BaselineConfig>,
    /// 行为统计基线：审计链 → 7 天滚动基线 → 阈值偏离检测
    /// 与报告落盘。None = 全默认（enabled=true、间隔 1h——纯观测面）。
    /// 见 [`BehaviorBaselineConfig`]。
    #[serde(default)]
    pub behavior_baseline: Option<BehaviorBaselineConfig>,
    /// 敏感级路由：入站请求敏感级信号 × model_list `data_class`
    /// 声明 → 路由闸。缺省关（零行为变化——开了才有约束）。
    #[serde(default)]
    pub data_routing: DataRoutingConfig,
    /// 数据跨境：入站请求敏感级信号 × model_list `region`
    /// 声明 × 允许区域集 → 跨境闸。缺省关（零行为变化）。
    #[serde(default)]
    pub data_residency: DataResidencyConfig,
    /// MCP 装前扫描门（W2 批三 #14）。None = 缺省 Off（现形态零突变）。
    /// BUG-20261214-036：W2 批三只加了 raw JSON 读面
    /// （`resolve_preinstall_scan` 走 JSON path），typed 模型没加字段
    /// → 任何 typed 全量落盘（config.set/handler save 族）把本键静默
    /// 抹掉 = 安全门静默降级 Off。typed 收编后 round-trip 保键。
    #[serde(default)]
    pub preinstall_scan: Option<PreinstallScanFlagConfig>,
}

/// 装前扫描门开关（`security.preinstall_scan` 段）。裁决模式单一真相源
/// 仍是 `resolve_preinstall_scan` 的 raw 读（strict 档强制 Enforced 压过
/// 显式键）——typed 字段只为 round-trip 保键，不参与裁决。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PreinstallScanFlagConfig {
    /// 显式 true → [`crate::resolve_preinstall_scan`] 给 On（非 strict 档）。
    #[serde(default)]
    pub enabled: bool,
}

/// 敏感级路由配置（`security.data_routing` 段，W5）。
///
/// 开启后：入站用户文本经 DLP + 凭据扫描产出请求敏感级（low/medium/high），
/// 若活跃模型 `data_class` 声明低于该级 → 本轮请求被拒（诚实文案给达标
/// 模型清单与 /model 提示；blocked 消息不进会话历史）。缺省 false =
/// 扫描仍照常 log-only 记账（入站语义不变），只是不拒绝。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DataRoutingConfig {
    /// 总开关（Default = false = 零行为变化；derive 与 serde 缺省同向，
    /// BUG-20261031-226 纪律）。
    pub enabled: bool,
}

/// 数据跨境配置（`security.data_residency` 段，W6）。
///
/// 开启后：入站用户文本经 DLP + 凭据扫描产出请求敏感级（与 #28 同核），
/// Medium/High 级请求若活跃模型 `region` 声明未申报或不在
/// `allowed_regions` 允许集 → 跨境事件（`action=block` 缺省=本轮拒绝；
/// `action=warn`=放行但审计链 + #53 告警记账——申报证据面）。Low 级
/// （公开数据）不论区域放行。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DataResidencyConfig {
    /// 总开关（Default = false = 零行为变化；derive 与 serde 缺省同向）。
    pub enabled: bool,
    /// 允许的数据驻留区域集（大小写不敏感比对；模型 `region` 声明命中
    /// 任一条即视为区域内。空集 = 所有已申报区域都不在允许集——全拦，
    /// 这是有意义的严格姿态不是配置错误）。
    pub allowed_regions: Vec<String>,
    /// 处置动作：`"block"`（缺省，本轮拒绝）| `"warn"`（放行 + 记账）。
    /// 未知值回落缺省 block（保护优先）。
    pub action: String,
}

/// 处置联动配置（`security.response` 段，W3 批二）。
/// 触发源 = #53 事件流中 level ≥ HIGH 的事件（estop 触发 / turn_guard
/// 熔断硬停 / 记忆隔离入区等既有告警事件族全部 High+ 级，自然落闸）。
/// 窗口内高危事件数 ≥ [`Self::high_events_per_window`] 且未处于处置episode
/// 时触发一轮处置（episode 锁：触发后同窗口不重复触发，窗口静默自然重臂）。
///
/// **四动作缺省全关**——自动处置有误伤面，保守起步；每次实际执行的动作
/// 都落审计链（有链时）+ tracing WARN。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityResponseConfig {
    /// 总闸（**缺省 false**——与四动作各自的键正交：总闸关 = 执行器整体
    /// 不消费事件；总闸开但某动作关 = 只执行开了的动作）。
    pub enabled: bool,
    /// 动作①看板挂评论：对涉事节点当前 in_progress 的派发单挂系统评论
    /// （事件 kind + 归因 + 会话锚点）。本节点侧评论本节点名下的单子；
    /// master 收到 worker 暂停通知时按本节点本键决定是否代挂评论。
    pub board_comment: bool,
    /// 动作②worker 暂停派发：本节点加入 master 侧暂停注册表（board 派发
    /// matcher 跳过）；恢复 = 手动 `nodes.resume`。单机部署 no-op。
    pub pause_worker: bool,
    /// 动作③自动禁用插件：窗口内 wasm 插件工具（`plugin.<slug>.*`）触发
    /// 的事件 ≥ 阈值 → 涉事 slug 写 `config.plugin.wasm.json` enabled=false
    /// （与既有 disable 同路径；运行中 gateway 的热摘除走既有 ToolSync
    /// hook——本动作只写开关位，与 CLI enable/disable 同语义）。
    pub disable_plugin: bool,
    /// 动作④自动禁用技能：窗口内技能族工具（install_skill/skill_manage）
    /// 触发的事件 ≥ 阈值 → 技能进 `agents.skills_disabled` 禁用清单
    /// （loader 供给面过滤即时生效 + config.json 落盘重启保持）。
    pub disable_skill: bool,
    /// 触发阈值：窗口内 level ≥ HIGH 的事件数（缺省 3；0 视为缺省）。
    pub high_events_per_window: u32,
    /// 滚动窗口秒数（缺省 300；0 视为缺省）。窗口内条目按时间老化剪枝，
    /// 窗口清空 = episode 复位（处置自然重臂）。
    pub window_secs: u64,
}

impl SecurityResponseConfig {
    /// 现读 config.json 的 `security.response` 段（BOM 剥除 + 缺段 = None +
    /// 形态坏 = None）。缺省形态（未配置）是常态路径，纯读不落 WARN；
    /// 读失败 = 视为关闭（处置诚实降级不误动作）。执行器（nemesisbot）与
    /// WSAPI 投影（nemesis-web）同源消费——单一真相源，两处不各自手搓。
    pub fn read_from(config_path: &std::path::Path) -> Option<Self> {
        let raw = nemesis_utils::fsutil::read_config_string(config_path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let section = v.pointer("/security/response")?.clone();
        serde_json::from_value::<Self>(section).ok()
    }

    /// 阈值归一（0 视为缺省 3——「0 = 不限」在处置语境是危险语义，不提供）。
    pub fn effective_threshold(&self) -> u32 {
        if self.high_events_per_window == 0 {
            3
        } else {
            self.high_events_per_window
        }
    }

    /// 窗口秒数归一（0 视为缺省 300）。
    pub fn effective_window_secs(&self) -> u64 {
        if self.window_secs == 0 {
            300
        } else {
            self.window_secs
        }
    }
}

/// 环境基线核查配置（`security.baseline` 段，W3 批二 2026-12-05）。
///
/// 观测面默认开（段缺席与段在键缺同向 true——BUG-20261109-035 方向纪律，
/// 手写 `{"baseline": {}}` 不得静默关闭核查）。`interval_secs` 0/缺席 =
/// 缺省 86400（24h）。`enabled=false` 只关 gateway 启动/周期两路；WSAPI
/// `baseline.run` / CLI `security baseline` 手动触发不受闸（显式意志）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BaselineConfig {
    /// 总闸（缺省 true——核查是纯观测面，不拦截不改动）。
    pub enabled: bool,
    /// 周期核查间隔秒数（缺省 86400；0 视为缺省）。
    pub interval_secs: u64,
}

impl Default for BaselineConfig {
    /// 与段缺席的消费点缺省同向（enabled=true；间隔 0 归一走
    /// [`Self::effective_interval_secs`]）。
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 0,
        }
    }
}

impl BaselineConfig {
    /// 现读 config.json 的 `security.baseline` 段（BOM 剥除 + 缺段 = None +
    /// 形态坏 = None）。消费方（gateway 循环 / WSAPI 投影）同源——单一
    /// 真相源，两处不各自手搓（SecurityResponseConfig::read_from 同款）。
    pub fn read_from(config_path: &std::path::Path) -> Option<Self> {
        let raw = nemesis_utils::fsutil::read_config_string(config_path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let section = v.pointer("/security/baseline")?.clone();
        serde_json::from_value::<Self>(section).ok()
    }

    /// 周期间隔归一（0 视为缺省 86400）。
    pub fn effective_interval_secs(&self) -> u64 {
        if self.interval_secs == 0 {
            86_400
        } else {
            self.interval_secs
        }
    }
}

/// 行为统计基线配置（`security.behavior_baseline` 段，W5 2026-12-05）。
///
/// 审计链 → 7 天滚动基线（频率/类型/失败率三维；时长维度 v1 不做——
/// 链无执行时长字段）→ 阈值偏离检测 → #53 事件流 + 报告落盘。
/// 观测面默认开（段缺席与段内键缺同向 true——BUG-20261109-035 方向纪律）。
/// `enabled=false` 只关 gateway 启动/周期两路；WSAPI `security.behavior.run`
/// / CLI `security behavior` 手动触发不受闸（显式意志）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BehaviorBaselineConfig {
    /// 总闸（缺省 true——统计是纯观测面，不拦截不改动）。
    pub enabled: bool,
    /// 周期分析间隔秒数（缺省 3600；0 视为缺省）。
    pub interval_secs: u64,
    /// 基线窗口天数（D-window..D-1 切片；缺省 7）。
    pub window_days: u32,
    /// 频率规则倍率：今日总数 > max(K × 活跃日均, 下限)。
    pub freq_multiplier: f64,
    /// 频率规则绝对下限（防小基线噪声）。
    pub freq_floor_abs: u64,
    /// 类型规则倍率：单类型今日数 > max(K × 类型活跃日均, 下限)。
    pub type_multiplier: f64,
    /// 类型规则绝对下限。
    pub type_floor_abs: u64,
    /// 失败率规则增量：今日率 ≥ 基线率 + delta。
    pub fail_rate_delta: f64,
    /// 失败率规则今日 denied 下限（防 1/1=100% 噪声）。
    pub min_today_denies: u64,
    /// 样本闸：基线窗口总事件数低于此值 = 建立期，全规则静默只落报告。
    pub min_baseline_events: u64,
}

impl Default for BehaviorBaselineConfig {
    /// 与段缺席的消费点缺省同向（enabled=true；间隔 0 归一走
    /// [`Self::effective_interval_secs`]；阈值族缺省与
    /// `nemesis_security::behavior::Thresholds::default` 字段同形）。
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 0,
            window_days: 7,
            freq_multiplier: 3.0,
            freq_floor_abs: 20,
            type_multiplier: 5.0,
            type_floor_abs: 5,
            fail_rate_delta: 0.25,
            min_today_denies: 3,
            min_baseline_events: 10,
        }
    }
}

impl BehaviorBaselineConfig {
    /// 现读 config.json 的 `security.behavior_baseline` 段（BOM 剥除 +
    /// 缺段 = None + 形态坏 = None）。消费方（gateway 循环 / WSAPI / CLI）
    /// 同源——单一真相源（BaselineConfig::read_from 同款）。
    pub fn read_from(config_path: &std::path::Path) -> Option<Self> {
        let raw = nemesis_utils::fsutil::read_config_string(config_path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let section = v.pointer("/security/behavior_baseline")?.clone();
        serde_json::from_value::<Self>(section).ok()
    }

    /// 周期间隔归一（0 视为缺省 3600）。
    pub fn effective_interval_secs(&self) -> u64 {
        if self.interval_secs == 0 {
            3600
        } else {
            self.interval_secs
        }
    }

    /// 窗口天数归一（0 视为缺省 7；上限 90 防误配超长窗口拖慢切片）。
    pub fn effective_window_days(&self) -> u32 {
        if self.window_days == 0 {
            7
        } else {
            self.window_days.min(90)
        }
    }
}

/// 安全事件流配置（`security.alerts` 段，W3 批一）。
///
/// 缺省 = 告警常开（观测面零风险）但零出口配置（无 webhook 时只剩 SSE
/// 与 jsonl 落盘两出口）。`rules` 空时启用内置规则「level=critical 全量
/// 告警」；用户规则非空则完全替代内置（想两者兼得就显式写两条）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityAlertsConfig {
    /// 总闸（缺省 true——告警是观测面，不拦截不改动，默认开）。
    pub enabled: bool,
    /// webhook 出站 URL 列表（POST JSON envelope，5s 超时失败即弃不
    /// 重试）。URL 属配置层信任（与 model api_base 同语义）。
    pub webhooks: Vec<String>,
    /// 同 (rule, session_key) 限频窗口秒数（缺省 60；0 视为缺省）。
    pub cooldown_secs: u64,
    /// 每出口每分钟最多派发条数，超出聚合 digest（缺省 20；0 视为缺省，
    /// 与 cooldown 同款归一——消费面 `nemesis_security::alert::configure`
    /// 对 0 回落 DEFAULT_BUDGET_PER_MIN，不存在「0 = 不限」形态）。
    pub budget_per_min: u32,
    /// 用户告警规则（空 = 内置「critical 全量」；非空 = 完全替代）。
    pub rules: Vec<AlertRuleConfig>,
}

impl Default for SecurityAlertsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            webhooks: Vec::new(),
            cooldown_secs: 0,
            budget_per_min: 0,
            rules: Vec::new(),
        }
    }
}

/// 单条告警规则：事件 JSON 记录上的一组 AND 条件 + 动作列表。
///
/// 条件求值复用 [`crate::eval_rules`] 的 `get_field`/`match_value` 原语
/// （批③收编的单一真相源）；字段路径作用于告警事件序列化记录
/// （kind/level/ts_ms/session_key/tool/summary）。批一动作词表只有
/// `"alert"`；未知动作在装配期 WARN 剥除（批二 #56 处置动作接力）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertRuleConfig {
    /// 规则 id（cooldown 键的一部分，非空）。
    pub id: String,
    /// AND 条件组（全过才算命中；op 词表 equals/contains/regex/exists/gt）。
    pub when: Vec<crate::eval_rules::Condition>,
    /// 动作列表（批一仅 `"alert"`）。
    pub actions: Vec<String>,
}

impl Default for AlertRuleConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            when: Vec::new(),
            actions: vec!["alert".to_string()],
        }
    }
}

impl Default for SecurityFlagConfig {
    /// 与 serde 字段级缺省 / 消费点 unwrap_or(true) 同向（缺省开）。
    fn default() -> Self {
        Self {
            enabled: true,
            level: default_security_level(),
            chat_scan: ChatScanConfig::default(),
            untrusted_wrap: true,
            result_scan: default_result_scan_mode(),
            rate_limit: RateLimitConfig::default(),
            alerts: None,
            response: None,
            baseline: None,
            behavior_baseline: None,
            data_routing: DataRoutingConfig::default(),
            data_residency: DataResidencyConfig::default(),
            preinstall_scan: None,
        }
    }
}
/// 用户习惯画像配置（B 线）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserProfileConfig {
    /// 默认关：开启后画像自动学习并注入（仅向前，不回溯）。
    #[serde(default)]
    pub enabled: bool,
    /// 置信度阈值（缺省 0.7）。
    #[serde(default)]
    pub confidence_threshold: Option<f64>,
    /// 注入条目上限（缺省 10）。
    #[serde(default)]
    pub max_entries: Option<usize>,
    /// 衰减天数（缺省 30：active→decaying；再 30 天→expired，两段同值）。
    #[serde(default)]
    pub decay_days: Option<i64>,
    /// 统计扫描间隔秒数（缺省 3600 = 每小时）。
    #[serde(default)]
    pub stats_scan_interval_secs: Option<u64>,
    /// 反思通道触发间隔（每 N 次扫描一次，缺省 20）。
    #[serde(default)]
    pub reflect_every_sweeps: Option<u32>,
    /// 反思通道触发：距上次反思的**新增用户消息数**闸（Forge 化重构 G1
    /// 主触发；缺省 25——活跃用户两天即可攒够，不必等 20 个小时 tick）。
    #[serde(default)]
    pub reflect_min_new_messages: Option<u32>,
    /// WSAPI/UI 行为遥测写闸（缺省 true）：关 = `wsapi_usage.jsonl` 不落盘
    /// （存储即隐私闸，不止不挖掘）。
    #[serde(default)]
    pub ui_telemetry: Option<bool>,
}

impl UserProfileConfig {
    /// 置信度阈值（缺省回落 user_profile 模块常量）。
    pub fn confidence_threshold_or(&self, default: f64) -> f64 {
        self.confidence_threshold.unwrap_or(default)
    }
    /// 注入条目上限（缺省 10；0 = 回落缺省，上限不允许关闭）。
    pub fn max_entries_or(&self, default: usize) -> usize {
        self.max_entries.filter(|m| *m > 0).unwrap_or(default)
    }
    /// 衰减天数（缺省 30）。
    pub fn decay_days_or(&self, default: i64) -> i64 {
        self.decay_days.filter(|d| *d > 0).unwrap_or(default)
    }
    /// 扫描间隔秒数（缺省 3600；非法值 0/负 = 回落缺省）。
    pub fn stats_scan_interval_secs_or(&self, default: u64) -> u64 {
        self.stats_scan_interval_secs
            .filter(|s| *s > 0)
            .unwrap_or(default)
    }
    /// 反思间隔 sweep 数（缺省 20；0 = 回落缺省，不允许关掉反思闸）。
    pub fn reflect_every_sweeps_or(&self, default: u32) -> u32 {
        self.reflect_every_sweeps
            .filter(|n| *n > 0)
            .unwrap_or(default)
    }
    /// 反思新增消息数闸（缺省 25；0 = 回落缺省——0 意味着恒触发，不是
    /// 合法语义）。
    pub fn reflect_min_new_messages_or(&self, default: u32) -> u32 {
        self.reflect_min_new_messages
            .filter(|n| *n > 0)
            .unwrap_or(default)
    }
    /// UI 遥测开关（缺省 true；None = 未配置走缺省）。
    pub fn ui_telemetry_enabled_or(&self, default: bool) -> bool {
        self.ui_telemetry.unwrap_or(default)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ForgeFlagConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClusterFlagConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryFlagConfig {
    #[serde(default)]
    pub enabled: bool,
    /// 记忆 dreaming（三段式记忆巩固；None = 全默认——enabled=false 关）。
    #[serde(default)]
    pub dreaming: Option<DreamingConfig>,
    /// 项2 P2 召回质量闸（None = 缺省——enabled=false 直通现状）。
    #[serde(default)]
    pub recall_gate: Option<RecallGateConfig>,
}

/// `memory.recall_gate` 配置节（项2 P2 召回质量闸）。
///
/// top-k 召回 → 一次批量小模型判相关（保留/丢弃）→ 过滤后注入。判定走
/// `model` 显式别名 → `agents.small_model` 回落链，**无主模型臂**——主模型
/// 每轮判召回正是闸要省的成本，链上无可用模型 = 诚实跳过（WARN 一次，
/// 直通现状）。判定失败/解析失败 = fail-open 全保留（不确定时判保留，
/// 绝不因闸失败丢注入）。默认关——多一次 LLM 调用是成本，opt-in。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallGateConfig {
    /// 总开关，默认 false（opt-in）。
    #[serde(default)]
    pub enabled: bool,
    /// 判定模型别名（空 = 走 agents.small_model 回落链）。
    #[serde(default)]
    pub model: String,
    /// 注入条数上限（闸后截断；0 = 不再截断，沿用 auto_inject top_k）。
    #[serde(default)]
    pub max_items: usize,
    /// 成本闸：召回候选 ≥ 该数才启用判定（低于 = 直通现状不花 token）。
    #[serde(default = "default_recall_gate_min_candidates")]
    pub min_candidates: usize,
    /// 判定缓存 TTL 秒（同 query+候选集短窗复用判定；0 = 用内置缺省）。
    #[serde(default = "default_recall_gate_cache_secs")]
    pub cache_secs: u64,
}

fn default_recall_gate_min_candidates() -> usize {
    4
}

fn default_recall_gate_cache_secs() -> u64 {
    300
}

impl Default for RecallGateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: String::new(),
            max_items: 0,
            min_candidates: default_recall_gate_min_candidates(),
            cache_secs: default_recall_gate_cache_secs(),
        }
    }
}

/// `memory.dreaming` 配置节（记忆巩固）。
///
/// sweep 挂载于 gateway 启动同步（job 名 `memory-dreaming:sweep`）；LLM 决策
/// 走 `agents.small_model` 通道（未配则回落主模型）。默认全关——dreaming 是
/// 自主改写记忆的行为，opt-in。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamingConfig {
    /// 总开关，默认 false（opt-in）。
    #[serde(default)]
    pub enabled: bool,
    /// sweep cron 表达式（5/6 字段，本地时间），默认每日 03:30。
    #[serde(default = "default_dreaming_cron")]
    pub cron: String,
    /// 每次 sweep 送 LLM 决策的候选条目上限（按 6 信号加权分取 topK）。
    #[serde(default = "default_dreaming_top_k")]
    pub top_k: usize,
    /// 6 信号权重逐项覆盖（None = 内置默认；未给的项用默认值）。
    #[serde(default)]
    pub weights: Option<DreamingWeightsConfig>,
}

impl Default for DreamingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cron: default_dreaming_cron(),
            top_k: default_dreaming_top_k(),
            weights: None,
        }
    }
}

/// 6 信号权重覆盖节。全部 Option——只覆盖用户显式给出的项。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DreamingWeightsConfig {
    /// 召回次数权重。
    #[serde(default)]
    pub recall: Option<f64>,
    /// 时间衰减（久未召回）权重。
    #[serde(default)]
    pub decay: Option<f64>,
    /// 条目冲突权重。
    #[serde(default)]
    pub conflict: Option<f64>,
    /// 冗余度权重。
    #[serde(default)]
    pub redundancy: Option<f64>,
    /// 年龄权重。
    #[serde(default)]
    pub age: Option<f64>,
    /// 来源可靠性（不可靠→更需审查）权重。
    #[serde(default)]
    pub source: Option<f64>,
}

fn default_dreaming_cron() -> String {
    "30 3 * * *".to_string()
}

fn default_dreaming_top_k() -> usize {
    8
}
