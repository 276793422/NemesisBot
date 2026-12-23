//! 【游离域标记 2026-12-11】日志清扫域已归目录 session/（批0 2026-12-11），仍未回归底层
//! crate（无归属，引擎整体未建家）。未来要修复、独立、继续整合。
//!
//! M7/M8（2026-10-27 整改批次三）：logs 统一 TTL 清扫器。
//!
//! 首批六族（session_logs / boundary / request_logs / terminal /
//! event_ledger / trash）此前零生命周期管理，只写不删，长跑实例磁盘占用
//! 单调增长。2026-11-06 横扫三轮补族：第一轮 **gateway / cluster_logs /
//! eval**（滚动日志无清理 / 集群请求日志无清理 / 评估报告无清理）；第二
//! 轮 **capture / dreaming / calibration / deliveries**（失败诊断捕获
//! / dreaming 报告 / 安全校准报告 / worker 交付 patch 留底）；第三轮
//! **heartbeat / ziwei / exec_checkpoints + cluster_logs legacy 平铺**
//! （心跳日志单文件不删 / 紫微诊断产物不删 / 交付门影子库崩溃孤儿 /
//! 二层清扫「意外平铺文件保守不动」规则漏掉的 `cluster_{date}.log`
//! 每日事件流）——十六族覆盖 logs/ 子树全部生产写方。2026-11-24 自学习
//! 洞察链路补第十七族 **forge_learn**（学习对话留痕 `forge/learn/
//! {ts}_{trigger}/`，写端在 forge 域不在 logs/ 根下——ziwei 跨根先例）。
//! 2026-12-07 国标巡检台账补第十八族 **content_safety_patrol**（
//! `logs/content_safety_patrol/{UTC 秒级 ts}.json` 平铺巡检报告文件族）。
//! 2026-12-09 事件记录账本补第十九族 **events**（`logs/events/
//! {rule_id}/` 规则目录族，mtime 随新记录刷新——活跃规则保命、冷规则
//! 整目录清；record.rs keep-last-100 是独立的第一道护栏）。
//! 2026-12-19 安全报告三族补齐第二十~二十二族 **security_baseline /
//! behavior_baseline / security_alerts**（BUG-20261219-011：12-05 W3/W5
//! 合规批同批生的 content_safety_patrol 进了族表，此三族漏——
//! behavior_baseline 缺省 enabled+1h 节奏是全产品最高频报告族；审计链
//! 是权威台账不在射程，security_logs 同理）。
//! 本模块按
//! `config.logs`（[`nemesis_config::LogsTtlConfig`]）逐族保留天数清扫：
//! 启动扫一次 + 每 6h 一拍（与 uploads sweeper 同拍），每族每拍限量
//! [`MAX_DELETIONS_PER_SWEEP`] 件防 IO 尖峰（扫不完下次周期继续）。
//!
//! 族语义要点：
//! - **request_logs** 的条目是 `{ts}_{rand}/` 会话**目录**（内含多轮 LLM
//!   请求/响应文件），按目录 mtime 整目录删；**trash**（会话回收站）、
//!   **eval**（评估报告 `{ts}_{slug}/`）与 **calibration**（安全校准报告
//!   `{ts}/`）同构——条目是整目录，目录入站后不再变化，mtime ≈ 入站
//!   时刻；按名排序 = 按时刻升序，超限量时最老的先进刀。其余族是平铺
//!   文件。
//! - **cluster_logs** 与 **capture** 都是**双层**目录（前者
//!   `{device}/{ts_ms}_{task}/`，后者 `{session}/{ts}_{signal}/`）：
//!   TTL 锚必须在子目录层——父目录 mtime 随新条目入站持续刷新，按父
//!   目录龄删永远杀不掉活跃父目录的旧条目；子目录清空后的父目录空壳
//!   一并摘除（非空即败的 rmdir 是竞态护栏），父目录下的意外平铺文件
//!   不动——例外：cluster_logs 根下的 `cluster_{date}.log` 是 legacy
//!   每日事件流的已知形态（[`crate::commands::gateway::post_agent`] 与
//!   双层 observer 同目录装配，`cluster_log.rs` 按日轮换只建不删），
//!   按族 TTL 删（第一轮「保守不动」规则的漏网，第三轮补上）。
//! - **heartbeat**（`logs/heartbeat.log`）与 **ziwei** 的
//!   `notify.jsonl` 是 logs 根/子目录下的**已知单文件**：整文件按自身
//!   mtime 判龄删（写方 `create(true)` 打开，删除后自重建；前者逐写
//!   开合、后者逐次通知开合，无常驻句柄）。
//! - **ziwei** 族另扫 `reports/ziwei-verify/{profile}/` 与
//!   `reports/ziwei-recover/{profile}/` 两棵 profile 报告目录树（诊断
//!   件，按目录龄整删）；`reports/{dest}` 用户点名输出不动。
//! - **exec_checkpoints**（`logs/exec_checkpoints/{task_id}.git/`）是
//!   交付门影子库的**崩溃孤儿**专用族：正常路径全部即用即清
//!   （delivery_gate.rs cleanup），只有进程崩溃窗口残留；默认 1 天短闸
//!   只收孤儿，不与正常交付生命周期竞争。
//! - **deliveries** 是 worker 侧 patch 留底（`{task_id}.patch`，只写不
//!   读——wire JSON 已上行，A 端 deliveries 表自包含），平铺文件族。
//! - **session_logs** 删 `{key}.jsonl` 时**配对同删** `{key}.meta.json`
//!   （不看 sidecar 自身年龄）——只删正文留 sidecar 会在 Logs 页产生
//!   幽灵会话条目。
//! - **event_ledger** 删除条件 = 超龄 **且末行 op==append**：truncate/fork
//!   行携带被删行全文 = chat_log 的唯一旁证，末行非 append 的账本保留
//!   （存量靠 TTL 自然老化，不做人工清账）。
//! - **terminal** 含回显密码（审计文件头有诚实注记），敏感面最短（默认 7d）。
//! - **trash** 默认 90d（拍板①：30 天太短）——回收站的存在意义就是「删了
//!   还能反悔」，保留期刻意长于所有日志族。条目删除走
//!   [`nemesis_agent::chat_trash::trash_purge_in`] 单点（与手动 purge 同一
//!   收敛）：清单在 = 先清 sessions/ 下 live todo 孤儿再删条目；直接整目录
//!   删会让修复前入站的旧形态条目（todo 副本不在条目内）把孤儿永久滞留。
//!
//! **刻意不清扫的 logs/ 子目录**（诚实边界，2026-11-06 三轮横扫裁决）：
//! `security_logs/`（安全审计判定流，自动删=自毁证据链；Merkle 审计链
//! 已迁 `workspace/security_chain/`（BUG-6 2026-11-25：与 logs 域分离，
//! 本 sweeper 域外，任何清扫/波及不再触链），
//! `sandbox_denials.jsonl`（安全拒绝取证台账，同审计链口径）、
//! `skin_scripts.log`（皮肤脚本同意审计证据，同审计链口径）、`dossiers/`
//! （用户交付物）、board archive `timeline.jsonl`（同 dossiers 口径）、
//! `flows/`（flow 引擎「磁盘=真相」不变量）、
//! `checkpoints/` + `project_checkpoints/`（影子 git 库，「无 gc (v1)」
//! 已声名边界）、`uploads/`（自有 7d sweeper）、`board_assets/`（board
//! 评论引用的图像资产——board 行永续，删资产=评论残缺）、
//! `subagent_tasks/`（live 注册表单文件覆写，不增长）、`vm_sync/`
//! （per-project baseline.json 覆写，项目数有界）、`skills/.cache/`
//! （技能缓存，miss=重取，logs 域外有手动清理面）。logs 域外的裁决：
//! `workspace/ziwei/`（runs/snapshots 自带 TTL+容量清扫）、
//! `workspace/data/receipts/`（connector 可撤销凭据台账，删=破坏撤销
//! 链）、`workspace/.discipline/`（纪律豁免审计证据）、forge 三 store
//! （学习语料数据域，opt-in）、workflow 执行记录 / memory stores（数据
//! 域历史）、voice `.part`（断点续传自愈点）、`reports/{dest}`（用户
//! 点名输出 = 交付物口径）；自管有界面：exec_worker journal（自压实）、
//! vm_bridge 镜像构建日志（每次构建截断重写）、turn_wal（单代轮转 +
//! 7d 恢复 TTL）、workspace_lease 双文件（定长）、guest 浏览器日志
//! （OS /tmp 重启即清）。
//!
//! 删除一律走 [`nemesis_utils::fsutil`] 韧性包装（Windows AV/索引器瞬时
//! 句柄是常态）；目录不存在 / 读不到 mtime / 末行不可解析 = 诚实跳过，
//! 不炸不清。`logs.ttl` 全 0 = 完全不装配清扫任务。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tracing::{info, warn};

use crate::commands::gateway::shutdown::{terminal_cancel_token, terminal_loop_tick};

/// 每族每拍删除上限（防 IO 尖峰；一次扫不完下次周期继续）。
const MAX_DELETIONS_PER_SWEEP: usize = 200;

/// 清扫周期间隔（6h，与 uploads TTL sweeper 同拍）。
const SWEEP_INTERVAL_SECS: u64 = 6 * 3600;

/// 一天的秒数。
const DAY_SECS: u64 = 86400;

/// 二十二族 TTL 值集（清扫循环每拍从 config 现读——2026-11-20 热生效语义，
/// 改键下拍生效无需重启；struct 本身仍是值快照，热度在读侧 `read_logs_ttl`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogsTtl {
    /// `logs/session_logs/` 保留天数（0=族关）。
    pub session_logs: u64,
    /// `logs/boundary/` 保留天数（0=族关）。
    pub boundary: u64,
    /// `logs/request_logs/` 保留天数（0=族关）。
    pub request_logs: u64,
    /// `logs/terminal/` 保留天数（0=族关）。
    pub terminal: u64,
    /// `logs/event_ledger/` 保留天数（0=族关）。
    pub event_ledger: u64,
    /// `logs/trash/sessions/`（会话回收站）保留天数（0=族关）。
    pub trash: u64,
    /// `logs/gateway/` 滚动日志保留天数（0=族关）。
    pub gateway: u64,
    /// `logs/cluster_logs/` 集群请求日志保留天数（0=族关；双层目录，
    /// TTL 锚在任务目录层）。
    pub cluster_logs: u64,
    /// `logs/eval/` 评估报告目录保留天数（0=族关）。
    pub eval: u64,
    /// `logs/capture/` 失败诊断捕获保留天数（0=族关；双层目录，
    /// TTL 锚在信号目录层）。
    pub capture: u64,
    /// `logs/dreaming/` dreaming 报告保留天数（0=族关）。
    pub dreaming: u64,
    /// `logs/calibration/` 安全校准报告目录保留天数（0=族关）。
    pub calibration: u64,
    /// `logs/deliveries/` worker 交付 patch 留底保留天数（0=族关）。
    pub deliveries: u64,
    /// `logs/heartbeat.log` 心跳日志单文件保留天数（0=族关；写方
    /// create(true) 逐写开合，删除后自重建）。
    pub heartbeat: u64,
    /// 紫微诊断产物保留天数（0=族关）：`logs/ziwei/notify.jsonl` 平铺 +
    /// `reports/ziwei-verify/{profile}/`、`reports/ziwei-recover/
    /// {profile}/` 目录族；`reports/{dest}` 用户点名输出不在射程。
    pub ziwei: u64,
    /// `logs/exec_checkpoints/{task_id}.git/` 交付门影子库崩溃孤儿保留
    /// 天数（0=族关；默认 1 天短闸——正常路径即用即清，此族只收崩溃
    /// 窗口残留）。
    pub exec_checkpoints: u64,
    /// `forge/learn/{ts}_{trigger}/` 学习对话留痕目录保留天数（0=族关；
    /// **不在 logs/ 根下**——写端 forge.rs trace_dir 落 forge 域，清扫端
    /// 按写端形态进族，ziwei 跨根先例）。
    pub forge_learn: u64,
    /// `logs/content_safety_patrol/` 内容安全巡检台账（`{UTC 秒级 ts}.json`
    /// 平铺报告文件族）保留天数（0=族关）。
    pub content_safety_patrol: u64,
    /// `logs/events/{rule_id}/` 事件载荷记录账本目录族保留天数（0=族关；
    /// TTL 锚在规则目录层，目录 mtime 随新记录刷新——活跃规则保命、冷
    /// 规则整目录清；record.rs keep-last-100 是独立的第一道护栏）。
    pub events: u64,
    /// `logs/security_baseline/` 环境基线核查报告平铺文件族保留天数
    /// （0=族关）。
    pub security_baseline: u64,
    /// `logs/behavior_baseline/` AEBA 行为基线报告平铺文件族保留天数
    /// （0=族关；写端缺省 enabled+1h 节奏）。
    pub behavior_baseline: u64,
    /// `logs/security_alerts/` 安全告警按日轮转 jsonl 保留天数（0=族关；
    /// 权威台账是 Merkle 审计链，不在本族射程）。
    pub security_alerts: u64,
    /// 会话 home 树 TTL（v3 批次 5 / C18：锚会话生命周期键；树新鲜保命、
    /// 树死亡整树进回收站。cluster worker 会话走 `session_tree_cluster`）。
    pub session_tree: u64,
    /// cluster worker 会话树 TTL（C18 族级分流，短闸）。
    pub session_tree_cluster: u64,
    /// 看板项目会话树 TTL（home_type=`board`；2026-12-01 看板项目会话化
    /// 改造 D2：项目 home 是长期过程资产，默认 0 = 永不自动清）。
    pub session_tree_board: u64,
}

impl Default for LogsTtl {
    fn default() -> Self {
        // 默认值与 LogsTtlConfig::default 同源口径（terminal 含回显密码，
        // 敏感面最短；trash 拍板① 90 天——回收站的存在意义就是「删了还能
        // 反悔」，保留期刻意长于所有日志族）。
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

impl LogsTtl {
    /// 从 config `logs` 段取值；None（缺键）= 全默认。
    pub fn from_config(cfg: Option<&nemesis_config::LogsTtlConfig>) -> Self {
        match cfg {
            Some(c) => Self {
                session_logs: c.session_logs,
                boundary: c.boundary,
                request_logs: c.request_logs,
                terminal: c.terminal,
                event_ledger: c.event_ledger,
                trash: c.trash,
                gateway: c.gateway,
                cluster_logs: c.cluster_logs,
                eval: c.eval,
                capture: c.capture,
                dreaming: c.dreaming,
                calibration: c.calibration,
                deliveries: c.deliveries,
                heartbeat: c.heartbeat,
                ziwei: c.ziwei,
                exec_checkpoints: c.exec_checkpoints,
                forge_learn: c.forge_learn,
                content_safety_patrol: c.content_safety_patrol,
                events: c.events,
                security_baseline: c.security_baseline,
                behavior_baseline: c.behavior_baseline,
                security_alerts: c.security_alerts,
                session_tree: c.session_tree,
                session_tree_cluster: c.session_tree_cluster,
                session_tree_board: c.session_tree_board,
            },
            None => Self::default(),
        }
    }

    /// 二十二族全 0 = 完全不装配清扫任务。
    pub fn all_disabled(&self) -> bool {
        self.session_logs == 0
            && self.boundary == 0
            && self.request_logs == 0
            && self.terminal == 0
            && self.event_ledger == 0
            && self.trash == 0
            && self.gateway == 0
            && self.cluster_logs == 0
            && self.eval == 0
            && self.capture == 0
            && self.dreaming == 0
            && self.calibration == 0
            && self.deliveries == 0
            && self.heartbeat == 0
            && self.ziwei == 0
            && self.exec_checkpoints == 0
            && self.forge_learn == 0
            && self.content_safety_patrol == 0
            && self.events == 0
            && self.security_baseline == 0
            && self.behavior_baseline == 0
            && self.security_alerts == 0
            && self.session_tree == 0
            && self.session_tree_cluster == 0
            && self.session_tree_board == 0
    }
}

/// 族判别（决定条目是文件还是会话目录 + 特殊删除条件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    SessionLogs,
    Boundary,
    RequestLogs,
    Terminal,
    EventLedger,
    Trash,
    Gateway,
    ClusterLogs,
    Eval,
    Capture,
    Dreaming,
    Calibration,
    Deliveries,
    Heartbeat,
    Ziwei,
    ExecCheckpoints,
    ForgeLearn,
    ContentSafetyPatrol,
    Events,
    SecurityBaseline,
    BehaviorBaseline,
    SecurityAlerts,
}

impl Family {
    fn name(&self) -> &'static str {
        match self {
            Family::SessionLogs => "session_logs",
            Family::Boundary => "boundary",
            Family::RequestLogs => "request_logs",
            Family::Terminal => "terminal",
            Family::EventLedger => "event_ledger",
            Family::Trash => "trash",
            Family::Gateway => "gateway",
            Family::ClusterLogs => "cluster_logs",
            Family::Eval => "eval",
            Family::Capture => "capture",
            Family::Dreaming => "dreaming",
            Family::Calibration => "calibration",
            Family::Deliveries => "deliveries",
            Family::Heartbeat => "heartbeat",
            Family::Ziwei => "ziwei",
            Family::ExecCheckpoints => "exec_checkpoints",
            Family::ForgeLearn => "forge_learn",
            Family::ContentSafetyPatrol => "content_safety_patrol",
            Family::Events => "events",
            Family::SecurityBaseline => "security_baseline",
            Family::BehaviorBaseline => "behavior_baseline",
            Family::SecurityAlerts => "security_alerts",
        }
    }

    /// request_logs / trash / eval / calibration 的条目是目录（整目录删）；
    /// exec_checkpoints（`{task_id}.git/`）、ziwei 的 profile 报告树
    /// （`{profile}/`）、forge_learn（`{ts}_{trigger}/` 学习对话留痕）与
    /// events（`{rule_id}/` 事件记录规则目录，mtime 随新记录刷新——活跃
    /// 规则保命、冷规则整目录清）同构目录族（ziwei 的 notify.jsonl 走
    /// [`sweep_single_file`]，不经此判定）；其余族是文件（cluster_logs /
    /// capture 双层走专用函数，不经此判定）。
    fn entries_are_dirs(&self) -> bool {
        matches!(
            self,
            Family::RequestLogs
                | Family::Trash
                | Family::Eval
                | Family::Calibration
                | Family::Ziwei
                | Family::ExecCheckpoints
                | Family::ForgeLearn
                | Family::Events
        )
    }
}

/// 单族单拍清扫统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepStats {
    /// 本拍删除件数（含 session_logs 的 .meta.json 配对同删）。
    pub deleted: u64,
    /// 删除重试耗尽仍残留的件数（诚实计数，交下拍重试）。
    pub failed: u64,
    /// 释放字节（会话目录按内部文件累计）。
    pub bytes_freed: u64,
}

/// 纯函数：mtime 距 `now` 是否超 `ttl_days`（`ttl_days=0` = 族关，恒否）。
///
/// `ttl_days` 是 config 值（无上界 u64）——裸乘在 `ttl_days > u64::MAX/86400`
/// （~2.14e14 天）时溢出：debug panic 杀死清扫任务；release 回绕出不可预测
/// 乘积，**可精确构造归零**（`2^57 × 86400 = 2^64 × 675 ≡ 0` → `age >= 0`
/// 恒真 → 该族不分年龄整族误删，trash 回收站同罹）。饱和封顶后巨值语义
/// 诚实落「保留一切」（同族先例：R735 usage_store 入口钳制、spill.rs
/// cleanup_expired saturating_mul——本形态第三处漏网）。
fn is_expired(mtime: SystemTime, ttl_days: u64, now: SystemTime) -> bool {
    if ttl_days == 0 {
        return false;
    }
    now.duration_since(mtime)
        .map(|age| age.as_secs() >= ttl_days.saturating_mul(DAY_SECS))
        .unwrap_or(false)
}

/// 账本文件末行 op 探针（LedgerEntry 私有类型——本地最小 serde 形态；
/// LedgerEntry 序列化时 body flatten，`op` 在顶层）。
#[derive(serde::Deserialize)]
struct LedgerOpProbe {
    #[serde(default)]
    op: String,
}

/// 纯函数：账本字节流末个非空行的 op 是否 `append`。
///
/// 末行是 truncate/fork / 不可解析 / 文件为空 → false（诚实保留——
/// truncate 行携带 chat_log 的唯一旁证正文，宁可多留不可误删）。
fn ledger_tail_is_append(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let Some(last) = text.lines().rev().find(|l| !l.trim().is_empty()) else {
        return false;
    };
    serde_json::from_str::<LedgerOpProbe>(last)
        .map(|p| p.op == "append")
        .unwrap_or(false)
}

/// 会话目录字节量（request_logs 条目内部文件累计；读不到的项跳过——
/// 尺寸只服务 INFO 日志，读失败不值得让清扫失败）。
///
/// BUG-20261113-137：目录下探判定用 `DirEntry::file_type()`（**非跟随**，
/// 等价 symlink_metadata）——旧形态 `Path::is_dir()` 跟随链接，条目内
/// junction/symlink 环（agent 可用 `mklink /J` 无特权在 workspace logs
/// 子树内种）= 无限递归栈溢出，gateway 崩溃级（stack overflow 不可捕获）；
/// 外指链接 = 越界统计。BUG-20261110-059 统一守卫形态（checkpoint/gc.rs
/// dir_size 先例）——该轮 24 位点枚举漏网的第 25 处。
/// pub(crate)（v3 批次 5）：session homes-audit 对账 CLI 复用同一实现
/// （链接不跟随守卫单一真相源，不各处复抄递归）。
pub(crate) fn dir_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.filter_map(|e| e.ok()) {
            let p = e.path();
            let Ok(ft) = e.file_type() else {
                continue; // 消失/不可达条目不计不入栈
            };
            if ft.is_symlink() {
                continue; // 链接条目（含 Windows junction）不跟随
            }
            if ft.is_dir() {
                total += dir_size(&p);
            } else if let Ok(m) = e.metadata() {
                total += m.len();
            }
        }
    }
    total
}

/// v3 批次 5 / 7B（C18）：锚会话树臂——SessionLogs 族内锚 meta 命中的
/// 会话生命周期改由树 TTL 裁决，平面 meta 自身的龄只当**第一道闸**（见
/// [`sweep_family`] 分派点注记）。裁决链：
/// 1. stem 正推会话键 → `anchor_of` 读 meta 路由锚；缺席/不受控 =
///    `Ok(None)`（调用方落平面路径，原行为——无锚会话族 TTL 平面删）；
/// 2. 锚命中 → `home_type` == cluster 类型段选 `cluster_ttl`（worker 会话
///    是任务态数据，短闸快清）== board 类型段选 `board_ttl`（看板项目会话
///    长期资产，默认 0 永不清），否则 `tree_ttl`；TTL = 0 = 树臂族关，
///    `Ok(Some((false, 0)))` 跳过（锚会话的平面件归树臂管，不走平面删）；
/// 3. 树新鲜（[`tree_freshness`] 在 TTL 内）= 整会话保命——**哪怕平面
///    meta 很老**（防「活跃长命会话被旧 meta 杀」：append 只更新
///    chat_log.jsonl 自身 mtime，flat meta 未必刷新）；树缺席 = 回落平面
///    件自身龄（已在第一道闸过期 → 落平面路径照删，人工删树的会话恢复
///    平面生命周期）；
/// 4. 树死亡 = 尺寸先算（进站后问不到）→ [`trash_chat_log_in`] 整树 +
///    锚 meta + 平面 jsonl 残留一并进回收站（可恢复），不走平面删除。
///
/// 返回：`Ok(None)` = 无锚落平面路径；`Ok(Some((false, _)))` = 本会话
/// 不杀；`Ok(Some((true, bytes)))` = 已整树进站（bytes = 树 + 平面件，
/// 回收站内尺寸归 trash 族自报，此处只报 logs/ 侧释放量）；`Err` =
/// 进站失败（残留交下拍重试）。
fn session_tree_arm(
    loc: &nemesis_agent::chat_trash::TrashLocations,
    stem: &str,
    tree_ttl: u64,
    cluster_ttl: u64,
    board_ttl: u64,
    now: SystemTime,
) -> Result<Option<(bool, u64)>, String> {
    let key = stem_to_session_key(stem);
    let Some((home_id, home_type)) = loc.anchor_of(&key) else {
        return Ok(None);
    };
    let ttl = if home_type.as_deref()
        == nemesis_path::session_kind::SessionKind::Cluster.type_segment()
    {
        cluster_ttl
    } else if home_type.as_deref() == nemesis_path::session_kind::SessionKind::Board.type_segment()
    {
        // 看板项目会话（2026-12-01 看板项目会话化改造 D2）：项目 home 是
        // 长期过程资产（LLM 轮报文/spill/档案收拢点），生命周期由看板状态
        // 机管不由日志 TTL 管——专用第三闸，默认 0 = 永不自动清。
        board_ttl
    } else {
        tree_ttl
    };
    if ttl == 0 {
        return Ok(Some((false, 0)));
    }
    let tree = loc.home_tree_path(home_type.as_deref(), &home_id);
    let fresh = tree_freshness(&tree);
    if let Some(f) = fresh
        && !is_expired(f, ttl, now)
    {
        return Ok(Some((false, 0)));
    }
    // 树死亡（或缺席）：尺寸先算。树在 = 树递归尺寸 + 两平面件；树缺席
    // = 两平面件（进站臂对缺席树仍会收平面件——锚 meta 在场即树形态条目）。
    let mut size = fresh.map(|_| dir_size(&tree)).unwrap_or(0);
    for p in [loc.log_path(&key), loc.meta_path(&key)] {
        if let Ok(m) = std::fs::metadata(&p) {
            size = size.saturating_add(m.len());
        }
    }
    match nemesis_agent::chat_trash::trash_chat_log_in(loc, &key, "ttl") {
        Ok(Some(_)) => Ok(Some((true, size))),
        Ok(None) => Ok(Some((false, 0))), // 四件全无 = 无可进站，无事发生
        Err(e) => Err(e),
    }
}

/// 锚会话树新鲜度（v3 批次 5 / 7B）：树目录 mtime 与**顶层条目** mtime
/// 的最大值。只看一层的原因：append 更新的是 chat_log.jsonl 自身 mtime
/// （顶层条目覆盖），新轮次更新的是 `llm/` 目录 mtime（顶层条目覆盖）；
/// 再深的嵌套写（往既有资产文件内写）不刷任何顶层条目 = 会话按休眠计，
/// TTL 照走（对话活动必刷顶层，资产静改不续命是刻意口径）。树目录自身
/// mtime 也入最大值（首个条目落盘的瞬间即算活跃起点）。树缺席 = None
/// （调用方回落平面件自身龄）。非跟随元数据（DirEntry::metadata ≈
/// symlink_metadata），链接条目不透读——与 [`dir_size`] 同一守卫口径。
fn tree_freshness(tree: &Path) -> Option<SystemTime> {
    let mut newest = std::fs::metadata(tree).ok()?.modified().ok()?;
    if let Ok(entries) = std::fs::read_dir(tree) {
        for e in entries.filter_map(|e| e.ok()) {
            if let Ok(m) = e.metadata()
                && let Ok(mt) = m.modified()
            {
                newest = newest.max(mt);
            }
        }
    }
    Some(newest)
}

/// stem → 会话键正推。sanitize_path_segment 幂等（`sanitize(stem)==stem`）
/// ⇒ stem 即键的稳定正推——寻址面（meta_path / todo / 回收站条目名）
/// 全部由键正推 sanitize 命中同文件，本值只喂 `anchor_of` 读 meta。web
/// 形态键经前缀无损反推（`agent_main_session_<sid>` →
/// `agent:main:session:<sid>`——`:` 被折成 `_` 后字符级反推不可行，前缀
/// 还原是唯一无损通道；净化前缀由 [`nemesis_utils::sanitize_path_segment`]
/// 对 [`nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX`] 现算，不手抄字
/// 面量）；其余键原样 stem（display 略损可接受）。
fn stem_to_session_key(stem: &str) -> String {
    let sanitized_prefix =
        nemesis_utils::sanitize_path_segment(nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX);
    match stem.strip_prefix(&sanitized_prefix) {
        Some(sid) => format!("{}{}", nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX, sid),
        None => stem.to_string(),
    }
}

/// SessionLogs 族条目 stem 剥取：认领 `{key}.jsonl` / `{key}.meta.json`
/// 两种会话形态（其余文件——意外混入的杂件——返回 None 走原路径）。
fn session_stem_of(path: &Path) -> Option<String> {
    let name = path.file_name().and_then(|n| n.to_str())?;
    name.strip_suffix(".meta.json")
        .map(str::to_string)
        .or_else(|| {
            name.strip_suffix(".jsonl")
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
}

/// 单族单拍：列目录 → 按名字排序（read_dir 顺序是平台实现细节，显式排）
/// → 逐条验龄 → 过限即删（fsutil 韧性包装）→ 超限量即止。
///
/// `trash_loc` 仅 [`Family::Trash`] 消费：条目删除走
/// [`nemesis_agent::chat_trash::trash_purge_in`] 单点（先清 live todo 孤儿
/// 再删条目，与手动 purge 同语义）；None（非 trash 族）回落整目录直删。
/// SessionLogs 正文删除后的随葬面（2026-11-19 删除残留修复）：FTS 索引 /
/// event_ledger / store json 三面与正文同生命周期（正文没了 = 会话死），
/// 不得以孤儿滞留到各自 TTL。capture 目录不在此列——capture 目录名用
/// capture_sink 私有 sanitize 命名，从 stem 反推不可靠，由 capture 族自身
/// TTL 收敛（写端同构拼装，路径真相源 = logs 根 + 固定段）。
///
/// `tree_ttl` = `(session_tree, session_tree_cluster, session_tree_board)`
/// （v3 批次 5 / C18 + 2026-12-01 看板项目会话化 D2）：仅
/// [`Family::SessionLogs`] 消费——条目过平面 mtime 第一道闸（族 TTL）后，
/// 锚 meta 命中的会话改由树 TTL 终裁（树新鲜保命 / 树死亡整树进回收
/// 站，见 [`session_tree_arm`]）。其他族传任意值（分派点被族判定闸住）。
struct SessionLogCascade {
    ledger_dir: PathBuf,
    sessions_dir: PathBuf,
}

fn sweep_family(
    dir: &Path,
    ttl_days: u64,
    family: Family,
    now: SystemTime,
    trash_loc: Option<&nemesis_agent::chat_trash::TrashLocations>,
    session_cascade: Option<&SessionLogCascade>,
    tree_ttl: (u64, u64, u64),
) -> SweepStats {
    let mut stats = SweepStats::default();
    if ttl_days == 0 {
        return stats; // 族关：零触碰（连目录都不读）
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return stats; // 目录不存在 = 无可清扫（诚实静默，不为缺目录刷日志）
    };
    // BUG-20261127-033：条目分类用 `DirEntry::file_type()`（非跟随，同
    // dir_size 的 BUG-20261113-137 守卫形态）。旧形态对每个 path 走
    // `std::fs::metadata`（跟随）：外指 junction/symlink 条目（agent 可
    // `mklink /J` 无特权在 workspace logs 子树内种）会以目标的 mtime 验龄
    // 并删除链接本身——链接是未知形态（保守不动哲学），且 dir_size 穿链接
    // 统计会把外部树字节谎报进 bytes_freed。
    let mut paths: Vec<(PathBuf, std::fs::FileType)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_type().ok().map(|ft| (e.path(), ft)))
        .collect();
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, ft) in paths {
        if stats.deleted >= MAX_DELETIONS_PER_SWEEP as u64 {
            break;
        }
        if ft.is_symlink() {
            continue; // 链接条目（含 Windows junction）不分类不删不穿
        }
        // 条目年龄：读不到 mtime = 跳过（保留，诚实——不确定的东西不动）。
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        if !is_expired(mtime, ttl_days, now) {
            continue;
        }
        // 锚会话树臂分派（v3 批次 5 / 7B，仅 SessionLogs 族 + 回收站在
        // 场）：平面 mtime 过第一道闸（族 TTL）后，锚 meta 命中的会话改由
        // 树 TTL 终裁——树新鲜 = 保命跳过（`continue`，本条不删）；树死亡
        // = 整树进回收站并计数跳过（平面删除路径不执行——整树条目已含
        // 平面件，再走平面删会与条目内容脱钩）。Err = 进站失败计数留痕，
        // 残留交下拍重试；Ok(None) = 无锚，落平面路径（原行为）。
        if family == Family::SessionLogs
            && let Some(loc) = trash_loc
            && let Some(stem) = session_stem_of(&path)
        {
            match session_tree_arm(loc, &stem, tree_ttl.0, tree_ttl.1, tree_ttl.2, now) {
                Ok(Some((deleted, size))) => {
                    if deleted {
                        stats.deleted += 1;
                        stats.bytes_freed += size;
                    }
                    continue;
                }
                Err(e) => {
                    stats.failed += 1;
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "[LogsSweeper] session_logs 锚会话整树进站失败（残留交下拍重试）"
                    );
                    continue;
                }
                Ok(None) => {} // 无锚：落平面路径
            }
        }
        if family.entries_are_dirs() {
            // 会话目录：整目录删。尺寸先算（删完就问不到了）。
            let size = dir_size(&path);
            // Trash 族走 trash_purge_in 单点：绕过它会让 TTL 到期的旧形态
            // 条目（修复前入站、todo 副本不在条目内）把 sessions/ 下 live
            // 孤儿永久滞留——session_logs sidecar 配对同删的同构问题。
            // 清单缺失 = 原键不可信寻址，purge 内部跳过孤儿照删条目。
            // live todo 字节微小，不计入 bytes_freed。
            let res: Result<(), String> = if family == Family::Trash {
                match trash_loc.zip(path.file_name().and_then(|n| n.to_str())) {
                    Some((loc, name)) => nemesis_agent::chat_trash::trash_purge_in(loc, name),
                    None => nemesis_utils::fsutil::remove_dir_all_retry(&path)
                        .map_err(|e| e.to_string()),
                }
            } else {
                nemesis_utils::fsutil::remove_dir_all_retry(&path).map_err(|e| e.to_string())
            };
            match res {
                Ok(()) => {
                    stats.deleted += 1;
                    stats.bytes_freed += size;
                }
                Err(e) => {
                    stats.failed += 1;
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "[LogsSweeper] {} 会话目录删除重试耗尽（残留交下拍重试）",
                        family.name()
                    );
                }
            }
            continue;
        }
        // 平铺文件。event_ledger 追加条件：末行非 append（truncate/fork
        // 旁证）= 保留。
        if family == Family::EventLedger {
            let Ok(bytes) = std::fs::read(&path) else {
                continue; // 读不了 = 保留
            };
            if !ledger_tail_is_append(&bytes) {
                continue;
            }
        }
        // 活跃守卫在册（BUG-20261126-112，nemesis_utils::active_files）=
        // 有写入方仍持 append 句柄（当前注册族：PTY 审计日志）：Unix
        // unlink 不受打开句柄阻挡，删了会把后续写入引进已断链 inode。
        // 跳过留给句柄退场后的下拍（拼写漂移退化为 miss = 保守方向）。
        if nemesis_utils::active_files::is_active(&path) {
            continue;
        }
        let size = meta.len();
        match nemesis_utils::fsutil::remove_file_retry(&path) {
            Ok(()) => {
                stats.deleted += 1;
                stats.bytes_freed += size;
                // session_logs：正文删除时配对同删 .meta.json sidecar
                //（不看 sidecar 自身年龄——幽灵会话条目防的正是它比正文新）。
                // 先 metadata 探存在（fsutil 对 NotFound 返 Ok，直接删会让
                // 计数把「本就没有 sidecar」也记成一刀）。
                if family == Family::SessionLogs
                    && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                {
                    let meta_sidecar = path.with_file_name(format!("{stem}.meta.json"));
                    if let Ok(sidecar_size) = std::fs::metadata(&meta_sidecar)
                        && nemesis_utils::fsutil::remove_file_retry(&meta_sidecar).is_ok()
                    {
                        // 配对件计入统计但不受限量卡（正文已删，
                        // sidecar 必须跟走，否则本拍就产生幽灵）。
                        stats.deleted += 1;
                        stats.bytes_freed += sidecar_size.len();
                    }
                    // 随葬级联（2026-11-19 删除残留修复；与用户删除链路
                    // delete_chat_log 同语义）：正文删除成功后 FTS 索引 /
                    // event_ledger / store json 三面跟随——正文没了 = 会话
                    // 死，索引继续命中 = I2 删即不可见破约，账本/上下文缓存
                    // 滞留 = 孤儿占盘。全部 best-effort（失败由各族 TTL
                    // 兜底：event_ledger 族末行 append 判定 / 7d store
                    // cleanup 下次启动）。
                    if let Some(c) = session_cascade {
                        // 裁剪矩阵闸（BUG-20261119-179）：history_search 模块
                        // 在 nemesis-agent 里由 feature 编译出——minimal-iot/
                        // desktop 档不含它，未门控引用 = E0433 整连接器缺席。
                        // 关 feature = FTS 索引本就不存在，跳过失效化即正确。
                        #[cfg(feature = "history-search")]
                        nemesis_agent::history_search::invalidate_session_stem(stem);
                        let ledger = c.ledger_dir.join(format!("{stem}.jsonl"));
                        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&ledger) {
                            tracing::warn!(
                                path = %ledger.display(),
                                error = %e,
                                "[LogsSweeper] session_logs 随葬：ledger 删除重试耗尽"
                            );
                        }
                        let ctx_json = c.sessions_dir.join(format!("{stem}.json"));
                        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&ctx_json) {
                            tracing::warn!(
                                path = %ctx_json.display(),
                                error = %e,
                                "[LogsSweeper] session_logs 随葬：store json 删除重试耗尽"
                            );
                        }
                    }
                }
            }
            Err(e) => {
                stats.failed += 1;
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "[LogsSweeper] {} 文件删除重试耗尽（残留交下拍重试）",
                    family.name()
                );
            }
        }
    }
    stats
}

/// 双层目录清扫（cluster_logs `{device}/{ts_ms}_{task}/` 与 capture
/// `{session}/{ts}_{signal}/` 同构共用）。
///
/// TTL 锚必须在**子目录层**：父目录 mtime 随新条目入站持续刷新，按父
/// 目录龄删会永远杀不掉活跃父目录的旧条目。子目录清空后父目录成空壳，
/// 一并摘除（列表页不积灰壳）；非空即败的 rmdir 是竞态护栏——摘除窗口
/// 内新条目落进来时诚实失败，新条目无恙。父目录下的意外平铺文件不动
/// （保守：未知形态不删）。
///
/// **ClusterLogs 族例外**（2026-11-06 三轮横扫）：根下的
/// `cluster_{date}.log` 是 legacy 每日事件流的**已知形态**
/// （`cluster_log.rs` 按日轮换只建不删，与双层 observer 同目录装配），
/// 按族 TTL 删；其余根级意外平铺文件维持保守不动。Capture 族根级文件
/// 一律不动。
fn sweep_two_level(dir: &Path, ttl_days: u64, now: SystemTime, family: Family) -> SweepStats {
    let mut stats = SweepStats::default();
    if ttl_days == 0 {
        return stats;
    }
    let Ok(parents) = std::fs::read_dir(dir) else {
        return stats;
    };
    // BUG-20261127-033：双层枚举全程非跟随（`DirEntry::file_type()`）。
    // 主害形态：根级 junction/symlink 条目指向 logs 子树外目录时，旧形态
    // `parent.is_file()`（跟随）判否 → `read_dir(&parent)` 穿链接枚举**外部
    // 目录的真实子目录** → 按本族 TTL 验龄删除——agent 可 `mklink /J` 无特权
    // 在 workspace logs 子树内种（BUG-20261113-137 同类威胁模型，该轮修的
    // dir_size 是只读统计面，本位点是**数据破坏面**：穿链接删外部真实数据）。
    // 守卫后：链接条目不分类不穿不入册（保守不动），真实目录照常清扫。
    let mut parent_entries: Vec<(PathBuf, std::fs::FileType)> = parents
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_type().ok().map(|ft| (e.path(), ft)))
        .collect();
    parent_entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (parent, pft) in parent_entries {
        if stats.deleted >= MAX_DELETIONS_PER_SWEEP as u64 {
            break;
        }
        if pft.is_symlink() {
            continue;
        }
        if pft.is_file() {
            // 根级平铺文件：仅 ClusterLogs 族认领 legacy 每日事件流形态。
            if family == Family::ClusterLogs && is_legacy_cluster_daily_log(&parent) {
                let Ok(meta) = std::fs::metadata(&parent) else {
                    continue;
                };
                let Ok(mtime) = meta.modified() else {
                    continue;
                };
                if !is_expired(mtime, ttl_days, now) {
                    continue;
                }
                // 活跃守卫在册（BUG-20261126-112）：cluster_log.rs 持常驻
                // 句柄（按日轮换，跨日零条目时 mtime 照旧过期），Unix
                // unlink 不受打开句柄阻挡——跳过留给句柄退场后的下拍。
                if nemesis_utils::active_files::is_active(&parent) {
                    continue;
                }
                let size = meta.len();
                match nemesis_utils::fsutil::remove_file_retry(&parent) {
                    Ok(()) => {
                        stats.deleted += 1;
                        stats.bytes_freed += size;
                    }
                    Err(e) => {
                        stats.failed += 1;
                        tracing::warn!(
                            path = %parent.display(),
                            error = %e,
                            "[LogsSweeper] {} legacy 每日事件流删除重试耗尽（残留交下拍重试）",
                            family.name()
                        );
                    }
                }
            }
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&parent) else {
            continue;
        };
        // BUG-20261127-033 子层同守卫：真实父目录下的链接子条目（指向外部
        // 旧目录）不验龄不删——remove_dir_all 顶层虽不跟随链接，删掉链接
        // 本身仍是「未知形态不动」哲学之外的行为，且 bytes_freed 会穿链接
        // 统计外部树字节。
        let mut child_entries: Vec<(PathBuf, std::fs::FileType)> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_type().ok().map(|ft| (e.path(), ft)))
            .collect();
        child_entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (child, cft) in child_entries {
            if stats.deleted >= MAX_DELETIONS_PER_SWEEP as u64 {
                break;
            }
            if cft.is_symlink() || !cft.is_dir() {
                continue;
            }
            // 子目录年龄：读不到 mtime = 跳过（保留，诚实）。
            let Ok(meta) = std::fs::metadata(&child) else {
                continue;
            };
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            if !is_expired(mtime, ttl_days, now) {
                continue;
            }
            let size = dir_size(&child);
            match nemesis_utils::fsutil::remove_dir_all_retry(&child) {
                Ok(()) => {
                    stats.deleted += 1;
                    stats.bytes_freed += size;
                }
                Err(e) => {
                    stats.failed += 1;
                    tracing::warn!(
                        path = %child.display(),
                        error = %e,
                        "[LogsSweeper] {} 子目录删除重试耗尽（残留交下拍重试）",
                        family.name()
                    );
                }
            }
        }
        // 空壳摘除：父目录已无条目时 rmdir（非空即败 = 竞态护栏）。
        // 失败 = 空壳留到下一拍（六小时后重试），不计 failed（无残留
        // 数据，只是名字壳）。内容口径：空壳判断用 read_dir 枚举。
        if dir_is_empty(&parent)
            && let Err(e) = nemesis_utils::fsutil::remove_dir_retry(&parent)
        {
            tracing::debug!(
                path = %parent.display(),
                error = %e,
                "[LogsSweeper] {} 父目录空壳摘除失败（下拍重试）",
                family.name()
            );
        }
    }
    stats
}

/// 目录是否无条目（空壳判断；读失败 = 非空保守）。
fn dir_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut rd| rd.next().is_none())
        .unwrap_or(false)
}

/// legacy 每日集群事件流文件名形态（`cluster_{YYYY-MM-DD}.log`，
/// `cluster_log.rs` 按日轮换；与双层 observer 同目录装配的唯一已知
/// 平铺形态）。
fn is_legacy_cluster_daily_log(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with("cluster_") && name.ends_with(".log")
}

/// 已知单文件族清扫（heartbeat.log / ziwei notify.jsonl 形态）：整文件
/// 按自身 mtime 判龄删，删除后写方 `create(true)` 自重建（两者都是逐写
/// 开合，无常驻句柄，删除不打断写方）。
fn sweep_single_file(path: &Path, ttl_days: u64, now: SystemTime, family: Family) -> SweepStats {
    let mut stats = SweepStats::default();
    if ttl_days == 0 {
        return stats; // 族关：零触碰
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return stats; // 文件不存在 = 无可清扫
    };
    if meta.is_symlink() {
        return stats; // BUG-20261127-033：链接形态保守不动（未知形态——
        // 链接指向的目标树不是本族射程，删链接只是徒劳拆件）
    }
    let Ok(mtime) = meta.modified() else {
        return stats; // 读不到 mtime = 保留（诚实）
    };
    if !is_expired(mtime, ttl_days, now) {
        return stats;
    }
    let size = meta.len();
    match nemesis_utils::fsutil::remove_file_retry(path) {
        Ok(()) => {
            stats.deleted = 1;
            stats.bytes_freed = size;
        }
        Err(e) => {
            stats.failed = 1;
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "[LogsSweeper] {} 单文件删除重试耗尽（残留交下拍重试）",
                family.name()
            );
        }
    }
    stats
}

/// ziwei 族混合形态清扫（三根）：`logs/ziwei/notify.jsonl` 平铺单文件 +
/// `reports/ziwei-verify/{profile}/`、`reports/ziwei-recover/{profile}/`
/// 两棵 profile 诊断报告目录树（走 [`sweep_family`] 目录族语义）。
/// `reports/{dest}`（用户点名输出 = 交付物口径）不在射程。
fn sweep_ziwei(ws: &Path, ttl_days: u64, now: SystemTime) -> SweepStats {
    let mut stats = sweep_single_file(
        &nemesis_path::logs_dir_in_workspace(ws)
            .join("ziwei")
            .join("notify.jsonl"),
        ttl_days,
        now,
        Family::Ziwei,
    );
    for root in [
        ws.join("reports").join("ziwei-verify"),
        ws.join("reports").join("ziwei-recover"),
    ] {
        let part = sweep_family(&root, ttl_days, Family::Ziwei, now, None, None, (0, 0, 0));
        stats.deleted += part.deleted;
        stats.failed += part.failed;
        stats.bytes_freed += part.bytes_freed;
    }
    stats
}

/// 二十二族全量扫一轮（纯文件系统操作，无全局态——测试直接打临时 workspace）。
/// 返回每族统计（零删除的族也在列，调用方决定日志口径）。
fn sweep_workspace_logs(ws: &Path, ttl: &LogsTtl, now: SystemTime) -> Vec<(Family, SweepStats)> {
    let logs_root = nemesis_path::logs_dir_in_workspace(ws);
    let session_logs_dir = nemesis_path::resolve_session_logs_dir_in_workspace(ws);
    let boundary_dir = nemesis_path::resolve_boundary_events_dir_in_workspace(ws);
    let request_logs_dir = nemesis_path::resolve_request_logs_dir_in_workspace(ws);
    let trash_dir = nemesis_path::resolve_trash_sessions_dir_in_workspace(ws);
    // terminal / event_ledger / eval / capture / dreaming / calibration /
    // deliveries / exec_checkpoints / content_safety_patrol /
    // security_baseline / behavior_baseline / security_alerts 无独立
    // resolver（pty.rs / event_ledger.rs / eval_worker.rs / capture_sink.rs /
    // dreaming_job.rs / security_calibrate.rs / delivery_gate.rs /
    // content_safety_patrol.rs / security baseline+behavior / alert.rs
    // 各自 join）——这里与写端同构拼装，路径真相源仍是 logs 根 + 固定段。
    let terminal_dir = logs_root.join("terminal");
    let event_ledger_dir = logs_root.join("event_ledger");
    let eval_dir = logs_root.join("eval");
    let capture_dir = logs_root.join("capture");
    let dreaming_dir = logs_root.join("dreaming");
    let calibration_dir = logs_root.join("calibration");
    let deliveries_dir = logs_root.join("deliveries");
    let exec_checkpoints_dir = logs_root.join("exec_checkpoints");
    let content_safety_patrol_dir = logs_root.join("content_safety_patrol");
    let security_baseline_dir = logs_root.join("security_baseline");
    let behavior_baseline_dir = logs_root.join("behavior_baseline");
    let security_alerts_dir = logs_root.join("security_alerts");
    let gateway_dir = nemesis_path::resolve_gateway_logs_dir_in_workspace(ws);
    let cluster_logs_dir = nemesis_path::resolve_cluster_logs_dir_in_workspace(ws);
    // forge_learn 族**不在 logs/ 根下**：写端 forge.rs trace_dir =
    // `<ws>/forge/learn/{ts}_{trigger}/`（forge 域自留痕），清扫端按写端
    // 形态进族（ziwei 跨根先例）。
    let forge_learn_dir = ws.join("forge").join("learn");
    // trash 族删除走 chat_trash::trash_purge_in 单点（与手动 purge 同一
    // 收敛：清单在 = 先清 sessions/ 下 live todo 孤儿再删条目）。寻址面
    // 用 with_dirs 按 ws 真相源拼装（sweeper 无全局态，测试打临时 ws），
    // 文件名格式与生产寻址同源。
    let trash_loc = nemesis_agent::chat_trash::TrashLocations::with_dirs(
        trash_dir.clone(),
        session_logs_dir.clone(),
        boundary_dir.clone(),
        nemesis_path::resolve_sessions_dir_in_workspace(ws),
        event_ledger_dir.clone(),
        capture_dir.clone(),
        ws.to_path_buf(),
    );
    // SessionLogs 正文随葬面（2026-11-19 删除残留修复）：FTS 索引由
    // invalidate_session_stem 摘（DB 内部寻址），ledger / store json 两面
    // 按同构 stem 命名跟随删。
    let session_cascade = SessionLogCascade {
        ledger_dir: event_ledger_dir.clone(),
        sessions_dir: nemesis_path::resolve_sessions_dir_in_workspace(ws),
    };
    let mut swept: Vec<(Family, SweepStats)> = [
        (Family::SessionLogs, session_logs_dir, ttl.session_logs),
        (Family::Boundary, boundary_dir, ttl.boundary),
        (Family::RequestLogs, request_logs_dir, ttl.request_logs),
        (Family::Terminal, terminal_dir, ttl.terminal),
        (Family::EventLedger, event_ledger_dir, ttl.event_ledger),
        (Family::Trash, trash_dir, ttl.trash),
        (Family::Gateway, gateway_dir, ttl.gateway),
        (Family::ClusterLogs, cluster_logs_dir, ttl.cluster_logs),
        (Family::Eval, eval_dir, ttl.eval),
        (Family::Capture, capture_dir, ttl.capture),
        (Family::Dreaming, dreaming_dir, ttl.dreaming),
        (Family::Calibration, calibration_dir, ttl.calibration),
        (Family::Deliveries, deliveries_dir, ttl.deliveries),
        (
            Family::ExecCheckpoints,
            exec_checkpoints_dir,
            ttl.exec_checkpoints,
        ),
        (Family::ForgeLearn, forge_learn_dir, ttl.forge_learn),
        (
            Family::ContentSafetyPatrol,
            content_safety_patrol_dir,
            ttl.content_safety_patrol,
        ),
        (Family::Events, logs_root.join("events"), ttl.events),
        (
            Family::SecurityBaseline,
            security_baseline_dir,
            ttl.security_baseline,
        ),
        (
            Family::BehaviorBaseline,
            behavior_baseline_dir,
            ttl.behavior_baseline,
        ),
        (
            Family::SecurityAlerts,
            security_alerts_dir,
            ttl.security_alerts,
        ),
    ]
    .into_iter()
    .map(|(family, dir, days)| {
        let stats = if family == Family::ClusterLogs || family == Family::Capture {
            sweep_two_level(&dir, days, now, family)
        } else {
            // trash_loc 两族消费：Trash（条目删除走 purge 单点）+
            // SessionLogs（锚会话树臂分派，见 session_tree_arm）。
            let loc =
                (family == Family::Trash || family == Family::SessionLogs).then_some(&trash_loc);
            let cascade = (family == Family::SessionLogs).then_some(&session_cascade);
            sweep_family(
                &dir,
                days,
                family,
                now,
                loc,
                cascade,
                (
                    ttl.session_tree,
                    ttl.session_tree_cluster,
                    ttl.session_tree_board,
                ),
            )
        };
        (family, stats)
    })
    .collect();
    // 非目录形态的两族后补（单文件 / 混合根），保持二十二族统计齐全。
    swept.push((
        Family::Heartbeat,
        sweep_single_file(
            &logs_root.join("heartbeat.log"),
            ttl.heartbeat,
            now,
            Family::Heartbeat,
        ),
    ));
    swept.push((Family::Ziwei, sweep_ziwei(ws, ttl.ziwei, now)));
    swept
}

/// 单次清扫入口（生产路径）：默认 workspace + 当前时钟，有动作才打 INFO。
fn run_sweep_once(ttl: &LogsTtl) {
    let ws = nemesis_path::default_path_manager().workspace();
    let now = SystemTime::now();
    for (family, stats) in sweep_workspace_logs(&ws, ttl, now) {
        if stats.deleted > 0 {
            info!(
                family = family.name(),
                deleted = stats.deleted,
                failed = stats.failed,
                bytes_freed = stats.bytes_freed,
                ttl_days = match family {
                    Family::SessionLogs => ttl.session_logs,
                    Family::Boundary => ttl.boundary,
                    Family::RequestLogs => ttl.request_logs,
                    Family::Terminal => ttl.terminal,
                    Family::EventLedger => ttl.event_ledger,
                    Family::Trash => ttl.trash,
                    Family::Gateway => ttl.gateway,
                    Family::ClusterLogs => ttl.cluster_logs,
                    Family::Eval => ttl.eval,
                    Family::Capture => ttl.capture,
                    Family::Dreaming => ttl.dreaming,
                    Family::Calibration => ttl.calibration,
                    Family::Deliveries => ttl.deliveries,
                    Family::Heartbeat => ttl.heartbeat,
                    Family::Ziwei => ttl.ziwei,
                    Family::ExecCheckpoints => ttl.exec_checkpoints,
                    Family::ForgeLearn => ttl.forge_learn,
                    Family::ContentSafetyPatrol => ttl.content_safety_patrol,
                    Family::Events => ttl.events,
                    Family::SecurityBaseline => ttl.security_baseline,
                    Family::BehaviorBaseline => ttl.behavior_baseline,
                    Family::SecurityAlerts => ttl.security_alerts,
                },
                "[LogsSweeper] 清扫完成"
            );
        }
        if stats.failed > 0 {
            tracing::warn!(
                family = family.name(),
                failed = stats.failed,
                "[LogsSweeper] 有件数删除重试耗尽（残留交下拍重试）"
            );
        }
    }
}

/// 装配清扫任务：启动扫一次 + 每 6h 一拍。**每拍现读 config `logs` 段**
/// （2026-11-20 热生效语义：改 TTL 下拍生效，无需重启——此前装配期快照
/// 传入，改 config 永不生效且 UI 无提示）。恒装配（全 0 只空转待命，
/// 否则全 0 启动后改键永不生效）；全 0 = 该拍跳过。
pub fn spawn_logs_sweeper(config_path: std::path::PathBuf) {
    match read_logs_ttl(&config_path) {
        Some(ttl) if !ttl.all_disabled() => {
            info!(
                session_logs_days = ttl.session_logs,
                boundary_days = ttl.boundary,
                request_logs_days = ttl.request_logs,
                terminal_days = ttl.terminal,
                event_ledger_days = ttl.event_ledger,
                trash_days = ttl.trash,
                gateway_days = ttl.gateway,
                cluster_logs_days = ttl.cluster_logs,
                eval_days = ttl.eval,
                capture_days = ttl.capture,
                dreaming_days = ttl.dreaming,
                calibration_days = ttl.calibration,
                deliveries_days = ttl.deliveries,
                heartbeat_days = ttl.heartbeat,
                ziwei_days = ttl.ziwei,
                exec_checkpoints_days = ttl.exec_checkpoints,
                forge_learn_days = ttl.forge_learn,
                content_safety_patrol_days = ttl.content_safety_patrol,
                events_days = ttl.events,
                interval_secs = SWEEP_INTERVAL_SECS,
                "[LogsSweeper] logs 二十二族 TTL 清扫装配（每拍现读 config，改键下拍生效）"
            );
        }
        Some(_) => {
            info!(
                "[LogsSweeper] logs 二十二族 TTL 全 0 —— 清扫待命（每拍现读 config，改键下拍生效）"
            );
        }
        None => {
            // BUG-20261127-034：config 读失败 = 待命（删除面不确定不动），
            // 下拍现读重试；不回落默认 TTL。
            info!("[LogsSweeper] config 读失败——清扫待命（下拍现读 config 重试）");
        }
    }
    tokio::spawn(async move {
        // BUG-20261118-172：run_sweep_once 是重阻塞 sync 清扫（二十二族遍历，
        // Trash 族经 trash_purge_in → fsutil::remove_file_retry /
        // remove_dir_all_retry 的 thread::sleep 退避最坏 ~4.4s/条目）——
        // 直跑 tokio worker 会阻塞 executor。fsutil.rs LOW-5 家族纪律：
        // spawn_blocking 移出（同族先例 anchors.rs、sessions.rs
        // BUG-20261031-248、outbox.rs BUG-20261114-013）。
        // 启动扫一次：全 0 / config 读失败（BUG-20261127-034）= 跳过
        //（待命态，下拍现读再判）。
        if let Some(startup_ttl) = read_logs_ttl(&config_path)
            && !startup_ttl.all_disabled()
            && let Err(e) = tokio::task::spawn_blocking(move || run_sweep_once(&startup_ttl)).await
        {
            warn!("[LogsSweeper] 启动清扫任务 join 失败: {e}");
        }
        let mut interval = tokio::time::interval(Duration::from_secs(SWEEP_INTERVAL_SECS));
        interval.tick().await; // 首 tick 立即返回，跳过（启动已扫过）
        loop {
            // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
            // re-park timer（家族纪律见 shutdown.rs 模块文档）。
            if !terminal_loop_tick(terminal_cancel_token(), interval.tick()).await {
                break;
            }
            // 每拍现读 config（热生效语义）；读失败 / 全 0 = 该拍跳过空转。
            let Some(ttl) = read_logs_ttl(&config_path) else {
                continue;
            };
            if ttl.all_disabled() {
                continue;
            }
            if let Err(e) = tokio::task::spawn_blocking(move || run_sweep_once(&ttl)).await {
                warn!("[LogsSweeper] 周期清扫任务 join 失败: {e}");
            }
        }
    });
}

/// 现读 config `logs` 段解析二十二族 TTL（热生效语义的读侧）。`None` =
/// config 读失败（含缺文件）——本拍跳过清扫（BUG-20261127-034：删除面的
/// 失败回落必须保守。旧形态回落 `LogsTtl::default()`，用户把族设 0（关）
/// 或长保留时，一次并发改写窗口/坏 config 就会让该拍按**默认值**删掉用户
/// 显式保留的数据——fail-open 方向；跳过一拍只是延迟 6h，代价不对称）。
/// config 解析成功但缺 `logs` 键 = `Some(LogsTtl::default())`（缺键=全默认
/// 的解析语义不变——那是用户的真实选择空间，不是读取失败）。
fn read_logs_ttl(config_path: &std::path::Path) -> Option<LogsTtl> {
    match nemesis_config::load_config(config_path) {
        Ok(cfg) => Some(LogsTtl::from_config(cfg.logs.as_ref())),
        Err(e) => {
            warn!("[LogsSweeper] config 读失败（{e}）——本拍跳过清扫（下拍重读）");
            None
        }
    }
}

#[cfg(test)]
mod tests;
