//! 【游离域标记 2026-12-11】事件（events）域检出为游离域：events_tool/event_drain 现住主模块
//! nemesisbot/src，无归属 crate。未来要修复、独立、继续整合。
//!
//! 事件驱动唤醒——`events` 单工具四 action：`add` / `delete` / `list` /
//! `history`（2026-12-09 会话自管工具族批 B，与 loops/goal 同族）。
//!
//! 结构自会话（hooks 先例）：schema **无 session_key 入参**——交付目标由
//! 宿主强制覆写为 `context.session_key`（模型无法给别的会话建规则）。
//!
//! add 结构护栏（无审批卡方案的替代安全层，计划 §五 B2）：
//! ① **kind 白名单**：`fs`/`webhook`/`proc` 三类开放；`sys`/`probe` 拒绝
//!    （sys 系统级事件源超出会话自管域；probe=command 是管理员配置面——
//!    事件源扩展计划钦定非模型发起）；
//! ② `fs`：路径必须 workspace 子树内（宿主 canonicalize 前缀判定，拒
//!    `..`/外部绝对路径；监视目标必须已存在——notify 无处可挂）；
//! ③ `webhook`：token 宿主生成（随机 hex，getrandom 硬失败拒绝弱凭据——
//!    cluster generate_token 先例），永不作为 agent 入参；回执携带完整
//!    回调 URL + token（token 即外部调用方凭据，agent 需转述给外部系统）；
//! ④ `proc`：job_id 必须是本会话 background_registry 在册作业
//!    （list_by_session_snapshot 精确 origin.session_key 匹配）——agent
//!    只能监控自己起的作业；
//! ⑤ 数值护栏（agent 面加严，管理面不动）：`cooldown ≥ 30s`；
//!    `max_per_hour` 禁 0（0=不限 = 无界唤醒风暴）；
//! ⑥ agent 创建规则总数 ≤ 50（`agent-` 前缀合计）；
//! ⑦ 规则 id 宿主生成（`agent-` 前缀 = 来源标记 + delete 权限判定复用）；
//! ⑧ estop 冻结期 add/delete 拒绝（新监视面/删除面；list/history 只读
//!    放行——驱动器侧冻结语义由泵承担，工具面补齐）。
//!
//! 校验复用 `rules.rs` 既有 per-kind 校验器同源（add 把新规则并入全集后
//! 走 `validate`——新规则被剔除 = 参数被校验器拒绝，剔除原因如实回灌），
//! agent 面加严项在其上层。
//!
//! 与 WSAPI `events.rules.save` 并发写：rules.json 文件锁（两端共持
//! `nemesis_events::lock_rules_file`——后写者整档覆盖不再静默吞掉先写者
//! 的规则；hooks `lock_hooks_file` RMW mutex 同款先例）。泵每 tick 检查
//! rules.json mtime——工具落盘后 ≤250ms 热重载，无需泵句柄。
//!
//! delete 创建者二分（2026-12-09 用户拍板，loops/goal 同款约束）：只删
//! `agent-` 前缀**且** deliver.session_key 匹配本会话的规则（双保险）；
//! 用户规则拒绝 + 指路（Dashboard 事件页 / WSAPI）。删除不动记录账本
//! （logs/events/ 落盘保留，history 仍可回查，TTL 清扫负责收敛）。
//!
//! history 读批 C 记录账本（`<ws>/logs/events/<rule_id>/`）：最近 N 条
//! （缺省 20，上界 100）返回摘要 + gate_result + 记录路径——「触发了吗/
//! 为什么被闸/全量在哪」一个 action 答完；点名 rule_id 与缺省合并两种
//! 形态都只在本会话自建规则视野内（读面同受创建者二分约束）。
//!
//! 注册面：仅主 agent（agent_factory 8i；项目 loop 工具子集不带）。tier
//! 策略：`min_tier=normal`（mail 8h 同款双闸——供给 + dispatch 秩比较，
//! hooks 先例的 normal 档）。
//!
//! 诚实边界：泵只在 gateway 常驻——headless `run`/`acp` 里 add 落盘的
//! 规则要到 gateway 下次启动（同 workspace）才有消费者；gateway 装配期
//! 传 `web_base_url`（display host + 配置端口），端口被占走查时回执注记
//! 以启动横幅实际监听为准。

use nemesis_agent::context::RequestContext;
use nemesis_events::{DeliverSpec, EventRule, WatchSpec};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const TOOL_NAME: &str = "events";

/// agent 创建规则 id 前缀（宿主生成 = 来源标记；delete/history/list 的
/// 创建者二分第一道保险）。
const AGENT_RULE_PREFIX: &str = "agent-";

/// agent 创建规则总数上限（`agent-` 前缀合计，跨会话）——无界规则面 =
/// 泵扫描/唤醒风暴的慢性预算。
const MAX_AGENT_RULES: usize = 50;

/// agent 面冷却下限（秒）。管理面允许 0=关；agent 面加严——事件驱动的
/// 唤醒每次都烧真实轮次，高频规则是慢性预算泄漏。
const AGENT_MIN_COOLDOWN_SECS: u64 = 30;

/// history 缺省条数与上界。
const HISTORY_DEFAULT_LIMIT: usize = 20;
const HISTORY_MAX_LIMIT: usize = 100;

/// webhook token 随机字节数（16B = 32 hex 字符）。
const WEBHOOK_TOKEN_BYTES: usize = 16;

/// 规则 id 随机字节数（4B = 8 hex 字符，`agent-` 前缀后）。
const RULE_ID_BYTES: usize = 4;

/// webhook 回调端点路径（与 nemesis-web events_webhook 路由同形——常量
/// 漂移由 handler 路由测试钉住）。
const WEBHOOK_ENDPOINT_PATH: &str = "/api/events/webhook/";

fn estop_frozen_msg() -> String {
    "急停（estop）已触发，事件规则增删冻结——释放急停后再试".to_string()
}

/// 随机 hex（token / 规则 id 共用）。getrandom 硬失败 = 拒绝生成弱凭据
/// （cluster generate_token 先例——随机源不可用时诚实地拒绝，不回退弱源）。
fn random_hex(byte_len: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; byte_len];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("系统随机源不可用（getrandom 失败: {e}），拒绝生成弱凭据"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// 事件规则单工具四 action（2026-12-09 会话自管工具族批 B）。
pub struct EventsTool {
    rules_path: PathBuf,
    records_dir: PathBuf,
    workspace_dir: PathBuf,
    estop: Arc<nemesis_agent::estop::EstopState>,
    background_registry: Arc<nemesis_agent::BackgroundProcessRegistry>,
    /// webhook 回执 URL 基座（gateway 装配期注入；None = headless——回执
    /// 只带路径）。
    web_base_url: Option<String>,
}

impl EventsTool {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rules_path: PathBuf,
        records_dir: PathBuf,
        workspace_dir: PathBuf,
        estop: Arc<nemesis_agent::estop::EstopState>,
        background_registry: Arc<nemesis_agent::BackgroundProcessRegistry>,
        web_base_url: Option<String>,
    ) -> Self {
        Self {
            rules_path,
            records_dir,
            workspace_dir,
            estop,
            background_registry,
            web_base_url,
        }
    }

    /// fs 监视根裁决：拒 `..` 组件（词法）→ 相对路径锚 workspace →
    /// canonicalize（监视目标必须已存在）→ workspace 子树前缀判定。
    /// 双侧 canonicalize 天然吃掉 8.3 短名/符号链接形态。
    fn canonical_workspace_path(&self, raw: &str) -> Result<PathBuf, String> {
        let p = Path::new(raw);
        if p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!(
                "路径 `{raw}` 含 `..`——fs 监视根必须写规范形式（workspace 子树内路径）"
            ));
        }
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.workspace_dir.join(p)
        };
        let canonical = std::fs::canonicalize(&joined).map_err(|e| {
            format!("路径 `{raw}` 不存在或不可达（fs 监视目标必须已存在——notify 无处可挂）: {e}")
        })?;
        let ws_canonical = std::fs::canonicalize(&self.workspace_dir)
            .map_err(|e| format!("workspace 目录不可达: {e}"))?;
        if !canonical.starts_with(&ws_canonical) {
            return Err(format!(
                "路径 `{raw}` 不在 workspace 子树内（canonical={}）——会话自管事件源不越界",
                canonical.display()
            ));
        }
        Ok(canonical)
    }

    /// proc 作业归属校验：job_id 必须是本会话 background_registry 在册
    /// 作业（origin.session_key 精确匹配；基线 start() 路径 origin=None
    /// 不归属任何会话，天然被拒）。
    fn assert_session_job(&self, job_id: u64, session_key: &str) -> Result<(), String> {
        let rows = self
            .background_registry
            .list_by_session_snapshot(session_key)
            .map_err(|e| format!("后台任务注册表暂不可读（{e}）——请稍后重试"))?;
        if rows
            .iter()
            .any(|r| r.get("id").and_then(|v| v.as_u64()) == Some(job_id))
        {
            return Ok(());
        }
        Err(format!(
            "作业 #{job_id} 不是本会话发起的后台任务（或已不在册）——agent 只能监控自己起的作业（background_start 返回的 id）"
        ))
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for EventsTool {
    fn description(&self) -> String {
        "Manage event-driven wake rules bound to THIS session: get notified \
         (an injected message) when file-system changes, external webhook \
         POSTs, or your own background job output matches. Actions: `add` — \
         create a rule (kind `fs` needs `path` inside the workspace, \
         optional `glob` / `content_pattern` new-line regex / `debounce_ms`; \
         kind `proc` needs `job_id` of a background job YOU started plus \
         `pattern` regex and optional `notify_start`; kind `webhook` needs \
         no source params — the host generates a callback token and the \
         receipt carries the callback URL for the external caller). Every \
         add needs `prompt` (the injected message template). Guardrails: \
         cooldown_secs >= 30, max_per_hour must be > 0 (0 = unlimited is \
         refused), at most 50 agent rules; sys/probe kinds are admin-only \
         and refused. `delete` — remove a rule by `rule_id`; ONLY rules \
         created by you in this session can be deleted (user-created rules \
         are refused). `list` — your rules with recent flush stats. \
         `history` — recent flush records (default 20): summary + \
         gate_result (why a wake was delivered or throttled) + record path \
         (full payload lives in the record file). Refused while e-stop is \
         engaged (add/delete)."
            .to_string()
    }

    fn min_tier(&self) -> Option<&str> {
        // normal+（hooks 档位先例；mail 8h 同款 min_tier 双闸形态）。
        Some("normal")
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["add", "delete", "list", "history"],
                    "description": "Which events operation to perform."
                },
                "kind": { "type": "string", "enum": ["fs", "webhook", "proc"], "description": "add: event source kind (sys/probe are admin-only)." },
                "path": { "type": "string", "description": "add kind=fs: watch root (must already exist inside the workspace)." },
                "glob": { "type": "string", "description": "add kind=fs: optional file-name wildcard (`*`/`?`); default = all files. No path separators — matches file names only (patterns containing `/` or `\\` never match and are rejected at load; narrow the watch root via `path` instead)." },
                "content_pattern": { "type": "string", "description": "add kind=fs: optional regex matched against NEW lines appended to changed files (log-file filtering)." },
                "debounce_ms": { "type": "integer", "minimum": 0, "description": "add kind=fs: same-path dedupe window in ms (default 500)." },
                "job_id": { "type": "integer", "minimum": 0, "description": "add kind=proc: background job id YOU started in this session (from background_start)." },
                "pattern": { "type": "string", "description": "add kind=proc: regex matched against the job's output lines." },
                "notify_start": { "type": "boolean", "description": "add kind=proc: also notify once when the job is first seen running (default false)." },
                "prompt": { "type": "string", "description": "add: injected message template. Placeholders by kind — fs: {count}/{path}/{paths}; proc: {count}/{line}/{job_id}; webhook: {count}/{payload}." },
                "cooldown_secs": { "type": "integer", "minimum": 30, "description": "add: per-rule cooldown seconds, >= 30 (default 60; 0/unlimited not allowed at agent level)." },
                "merge_window_secs": { "type": "integer", "minimum": 0, "description": "add: burst merge silence window seconds (default 5; 0 = deliver immediately)." },
                "max_per_hour": { "type": "integer", "minimum": 1, "description": "add: per-rule hourly delivery cap (default 10); 0 = unlimited is refused." },
                "rule_id": { "type": "string", "description": "delete/history: target rule id (see list)." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "history: max records returned (default 20, cap 100)." }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let parsed: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("args 不是合法 JSON: {e}"))?;
        let action = parsed
            .get("action")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("缺少 action（必填：add/delete/list/history）")?;
        match action {
            "add" => self.action_add(&parsed, context).await,
            "delete" => self.action_delete(&parsed, context).await,
            "list" => self.action_list(context).await,
            "history" => self.action_history(&parsed, context).await,
            other => Err(format!(
                "未知 action `{other}`（合法：add/delete/list/history）"
            )),
        }
    }
}

// ── 通用提取 helper ─────────────────────────────────────────────────

fn opt_str<'a>(parsed: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    parsed
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn opt_u64(parsed: &serde_json::Value, key: &str) -> Option<u64> {
    parsed.get(key).and_then(|v| v.as_u64())
}

/// BUG-20261227-063：max_per_hour 先验域后收窄——裸 `as u32` 会把 2^32+k
/// 静默回绕成 k（配置语义悄悄变成另一个合法值），超域 loud 拒绝。
fn agent_max_per_hour(parsed: &serde_json::Value) -> Result<Option<u32>, String> {
    parsed
        .get("max_per_hour")
        .and_then(|v| v.as_u64())
        .map(|v| -> Result<u32, String> {
            u32::try_from(v)
                .map_err(|_| format!("max_per_hour={v} 超出 u32 域（裸 as u32 会静默回绕）"))
        })
        .transpose()
}

impl EventsTool {
    // ── add ────────────────────────────────────────────────────────

    async fn action_add(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        // estop 全冻结：新增监视面也拒（list/history 只读放行）。
        if self.estop.is_engaged() {
            return Err(estop_frozen_msg());
        }
        let kind = opt_str(parsed, "kind").ok_or("缺少 kind（必填：fs/webhook/proc）")?;
        if !matches!(kind, "fs" | "webhook" | "proc") {
            return Err(format!(
                "kind `{kind}` 不在 agent 面白名单（fs/webhook/proc）——sys/probe 是管理员配置面（Dashboard 事件页 / WSAPI events.rules.save），事件源扩展不经模型发起"
            ));
        }
        let prompt = opt_str(parsed, "prompt").ok_or(
            "缺少 prompt（必填——唤醒注入模板；占位符按 kind：fs={count}/{path}/{paths}，proc={count}/{line}/{job_id}，webhook={count}/{payload}）",
        )?;

        // 数值护栏（agent 面加严；缺省值 60s/10 来自 rules.rs 缺省——均过闸）。
        let cooldown_secs = opt_u64(parsed, "cooldown_secs");
        if let Some(c) = cooldown_secs
            && c < AGENT_MIN_COOLDOWN_SECS
        {
            return Err(format!(
                "cooldown_secs={c} 低于 agent 面下限 {AGENT_MIN_COOLDOWN_SECS}s（管理面可设 0=关，agent 面加严——事件唤醒每次都烧真实轮次）"
            ));
        }
        let max_per_hour = agent_max_per_hour(parsed)?;
        if max_per_hour == Some(0) {
            return Err(
                "max_per_hour=0（不限）不在 agent 面放行——0 = 无界唤醒风暴；给具体上限（如 10）"
                    .to_string(),
            );
        }
        let merge_window_secs = opt_u64(parsed, "merge_window_secs");

        // kind 分派构造 WatchSpec（token/job_id/路径宿主裁决——见模块头护栏）。
        let mut watch = WatchSpec {
            kind: kind.to_string(),
            ..WatchSpec::default()
        };
        let receipt_extra;
        match kind {
            "fs" => {
                let raw_path = opt_str(parsed, "path")
                    .ok_or("fs 规则须 path（监视根，workspace 子树内、必须已存在）")?;
                watch.path = self.canonical_workspace_path(raw_path)?;
                watch.glob = opt_str(parsed, "glob").map(String::from);
                watch.content_pattern = opt_str(parsed, "content_pattern").map(String::from);
                watch.debounce_ms = opt_u64(parsed, "debounce_ms");
                receipt_extra = format!(
                    "监视 {}（glob：{}）{}",
                    watch.path.display(),
                    watch.glob.as_deref().unwrap_or("全部文件"),
                    watch
                        .content_pattern
                        .as_deref()
                        .map(|p| format!("，新增行正则过滤 `{p}`"))
                        .unwrap_or_default()
                );
            }
            "webhook" => {
                let token = random_hex(WEBHOOK_TOKEN_BYTES)?;
                watch.token = Some(token.clone());
                // 回执携带完整回调 URL + token（token 即外部调用方凭据）。
                // web_base 缺席（headless）= 只给路径；端口被占走查时实际
                // 端口以启动横幅/Dashboard 地址栏为准。
                let callback = match &self.web_base_url {
                    Some(base) => format!("{base}{WEBHOOK_ENDPOINT_PATH}{token}"),
                    None => format!(
                        "{WEBHOOK_ENDPOINT_PATH}{token}（host:port 以本网关实际监听地址为准）"
                    ),
                };
                receipt_extra = format!(
                    "回调地址（POST）：{callback}\ntoken：{token}（外部调用方凭据——转述给对接方，POST 该地址即投递到本会话）"
                );
            }
            "proc" => {
                let job_id = opt_u64(parsed, "job_id")
                    .ok_or("proc 规则须 job_id（background_start 返回的作业 id）")?;
                self.assert_session_job(job_id, &context.session_key)?;
                watch.job_id = Some(job_id);
                watch.pattern = Some(
                    opt_str(parsed, "pattern")
                        .ok_or("proc 规则须 pattern（输出行匹配正则）")?
                        .to_string(),
                );
                watch.notify_start = parsed.get("notify_start").and_then(|v| v.as_bool());
                receipt_extra = format!(
                    "监视后台作业 #{job_id} 输出（正则 `{}`）{}",
                    watch.pattern.as_deref().unwrap_or(""),
                    if watch.notify_start == Some(true) {
                        "，作业首次运行时额外通知一次"
                    } else {
                        ""
                    }
                );
            }
            other => unreachable!("白名单已收窄 fs/webhook/proc，未期分支: {other}"),
        }

        let deliver = DeliverSpec {
            // 结构自会话：schema 无 session_key 入参，宿主强制覆写（模型
            // 无法给别的会话建规则）。
            session_key: context.session_key.clone(),
            prompt: prompt.to_string(),
            cooldown_secs,
            merge_window_secs,
            max_per_hour,
            enabled: Some(true),
        };

        // RMW 锁内：parse（raw，坏规则保盘——BUG-20261212-040）→ 计数闸
        // → 生成 id → 并入全集 → rules.rs 同源校验（只裁决新规则存活）→
        // save **合并全集**（含既有坏规则——管理面契约「坏规则留盘 + 装载
        // 告警」，agent 操作不得静默抹掉用户自修材料）。parse Err（坏
        // JSON）= 诚实失败，绝不整档覆盖旧规则（hooks RMW 纪律同款）。
        let _guard = nemesis_events::lock_rules_file();
        let raw_rules = nemesis_events::parse_rules(&self.rules_path)?;
        if raw_rules
            .iter()
            .filter(|r| r.id.starts_with(AGENT_RULE_PREFIX))
            .count()
            >= MAX_AGENT_RULES
        {
            return Err(format!(
                "agent 创建规则总数已达 {MAX_AGENT_RULES} 上限——先 events(action=delete) 清理不再需要的规则"
            ));
        }
        let existing_ids: HashSet<&str> = raw_rules.iter().map(|r| r.id.as_str()).collect();
        let id = loop {
            let candidate = format!("{AGENT_RULE_PREFIX}{}", random_hex(RULE_ID_BYTES)?);
            if !existing_ids.contains(candidate.as_str()) {
                break candidate;
            }
        };
        let rule = EventRule {
            id: id.clone(),
            watch,
            deliver,
        };
        // 回执防风暴参数从 rule 读（deliver 已 move 进 rule）。
        let (cd, mw, mph) = (
            rule.deliver.cooldown_secs_or_default(),
            rule.deliver.merge_window_secs_or_default(),
            rule.deliver.max_per_hour_or_default(),
        );
        let mut merged = raw_rules;
        merged.push(rule);
        // 校验只在裁决面跑（新规则必须活过 rules.rs 同源校验——剔除 =
        // 参数被校验器拒绝，剔除原因如实回灌给模型自纠，不静默吞）；
        // 保存面用合并全集（坏规则保盘，见上）。
        let validated = nemesis_events::validate(merged.clone());
        if !validated.rules.iter().any(|r| r.id == id) {
            let marker = format!("id={id:?}");
            let why = validated
                .warnings
                .iter()
                .find(|w| w.contains(&marker))
                .cloned()
                .unwrap_or_else(|| "校验剔除（原因未回收）".to_string());
            return Err(format!("规则未过校验（rules.rs 同源校验器剔除）：{why}"));
        }
        nemesis_events::save_rules(&self.rules_path, &merged)?;

        Ok(format!(
            "已创建 {kind} 事件规则 {id}（绑定本会话，命中后注入本会话）。{receipt_extra}\n注入模板：{prompt}\n防风暴：冷却 {cd}s / 合并窗 {mw}s / 每小时上限 {mph}。泵热重载 ≤250ms 感知（rules.json mtime）。",
        ))
    }

    // ── delete（创建者二分——双保险）───────────────────────────────

    async fn action_delete(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        if self.estop.is_engaged() {
            return Err(estop_frozen_msg());
        }
        let rule_id = opt_str(parsed, "rule_id")
            .ok_or("缺少 rule_id（必填——events(action=list) 可见本会话规则清单）")?;

        let _guard = nemesis_events::lock_rules_file();
        // raw RMW（BUG-20261212-040）：坏规则保盘——删除只摘目标，不得
        // 顺带抹掉文件里既有的坏规则（管理面契约「留盘 + 装载告警」）。
        let raw_rules = nemesis_events::parse_rules(&self.rules_path)?;
        let rule = raw_rules.iter().find(|r| r.id == rule_id).ok_or_else(|| {
            format!("规则 {rule_id} 不存在（events(action=list) 查看本会话规则）")
        })?;
        // 创建者二分（2026-12-09 用户拍板核心约束，双保险）：第一道 =
        // `agent-` 前缀（宿主生成 id 的来源标记——用户规则永不带）；第二道
        // = deliver.session_key 精确匹配本会话。
        if !rule_id.starts_with(AGENT_RULE_PREFIX) {
            return Err(format!(
                "规则 {rule_id} 由用户创建（管理面），agent 无法删除——请告知用户经 Dashboard 事件页或 WSAPI events.rules.save 移除"
            ));
        }
        if rule.deliver.session_key != context.session_key {
            return Err(format!(
                "规则 {rule_id} 不是本会话创建的（deliver.session_key={}），拒绝删除",
                rule.deliver.session_key
            ));
        }
        let rules: Vec<EventRule> = raw_rules.into_iter().filter(|r| r.id != rule_id).collect();
        nemesis_events::save_rules(&self.rules_path, &rules)?;
        Ok(format!(
            "规则 {rule_id} 已删除（agent 自建自清）。泵热重载 ≤250ms 感知；落盘记录保留（logs/events/，history 仍可回查，TTL 清扫负责收敛）。"
        ))
    }

    // ── list ───────────────────────────────────────────────────────

    async fn action_list(&self, context: &RequestContext) -> Result<String, String> {
        let loaded = nemesis_events::load_rules(&self.rules_path)?;
        let mut rows = Vec::new();
        for r in loaded.rules.iter().filter(|r| {
            r.id.starts_with(AGENT_RULE_PREFIX) && r.deliver.session_key == context.session_key
        }) {
            // 命中计数简态：批 C 记录账本 retained 统计（delivered/dropped
            // 拆分；keep-100 滚动窗内口径——字段名带 _retained 诚实标注）。
            let records = nemesis_events::read_rule_records(&self.records_dir, &r.id, 100);
            let delivered = records
                .iter()
                .filter(|rec| rec.gate_result == nemesis_events::GateResult::Delivered)
                .count();
            rows.push(serde_json::json!({
                "id": r.id,
                "kind": r.watch.kind,
                "watch": watch_summary(r),
                "prompt": r.deliver.prompt,
                "enabled": r.deliver.enabled_or_default(),
                "cooldown_secs": r.deliver.cooldown_secs_or_default(),
                "max_per_hour": r.deliver.max_per_hour_or_default(),
                "flushes_retained": records.len(),
                "delivered_retained": delivered,
                "dropped_retained": records.len() - delivered,
                "last_flush": records.first().map(|rec| serde_json::json!({
                    "ts_ms": rec.ts_ms,
                    "gate_result": rec.gate_result,
                })),
            }));
        }
        serde_json::to_string(&serde_json::json!({
            "rules": rows,
            "note": "仅列本会话自建（agent- 前缀）规则；用户在管理面建的规则不进本视野。webhook token 仅本会话自建规则回显（转述外部调用方用）。"
        }))
        .map_err(|e| format!("serialize failed: {e}"))
    }

    // ── history（批 C 记录账本回查）────────────────────────────────

    async fn action_history(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let limit = opt_u64(parsed, "limit")
            .map(|v| (v as usize).min(HISTORY_MAX_LIMIT))
            .unwrap_or(HISTORY_DEFAULT_LIMIT)
            .max(1);
        // 读面创建者二分：点名 rule_id 必须是本会话 agent 规则；缺省 =
        // 本会话全部 agent 规则合并取最新 limit 条。缺席形态三分支给准确
        // 信号（不存在 / 用户规则 / 他会话规则）。
        let named = opt_str(parsed, "rule_id");
        let loaded = nemesis_events::load_rules(&self.rules_path)?;
        let owned: Vec<&EventRule> = loaded
            .rules
            .iter()
            .filter(|r| {
                r.id.starts_with(AGENT_RULE_PREFIX) && r.deliver.session_key == context.session_key
            })
            .collect();
        let targets: Vec<String> = match named {
            Some(id) => {
                let exists = loaded.rules.iter().find(|r| r.id == id);
                if !owned.iter().any(|r| r.id == id) {
                    return Err(match exists {
                        None => {
                            format!("规则 {id} 不存在（events(action=list) 查看本会话规则）")
                        }
                        Some(r) if !r.id.starts_with(AGENT_RULE_PREFIX) => {
                            format!("规则 {id} 由用户创建——agent 面只能回查自建规则的历史")
                        }
                        Some(_) => {
                            format!("规则 {id} 不是本会话创建的，agent 面不回查他会话规则的历史")
                        }
                    });
                }
                vec![id.to_string()]
            }
            None => owned.iter().map(|r| r.id.clone()).collect(),
        };
        if targets.is_empty() {
            return Ok(
                "本会话还没有 agent 创建的事件规则（events(action=add) 创建；events(action=list) 查看）"
                    .to_string(),
            );
        }
        // 各规则读 retained 全量（keep-100 上界内），合并按 (ts_ms, seq)
        // 降序取 limit。
        let mut merged: Vec<nemesis_events::EventRecord> = Vec::new();
        for id in &targets {
            merged.extend(nemesis_events::read_rule_records(
                &self.records_dir,
                id,
                100,
            ));
        }
        merged.sort_by_key(|rec| std::cmp::Reverse((rec.ts_ms, rec.seq)));
        merged.truncate(limit);
        let records: Vec<serde_json::Value> = merged
            .iter()
            .map(|rec| {
                serde_json::json!({
                    "rule_id": rec.rule_id,
                    "ts_ms": rec.ts_ms,
                    "seq": rec.seq,
                    "gate_result": rec.gate_result,
                    "count": rec.count,
                    "summary": rec.summary,
                    "record_path": nemesis_events::rule_record_dir(&self.records_dir, &rec.rule_id)
                        .join(format!("{}_{}.json", rec.ts_ms, rec.seq)),
                })
            })
            .collect();
        serde_json::to_string(&serde_json::json!({
            "records": records,
            "note": if merged.is_empty() {
                "暂无触发记录——规则尚未命中，或记录已被 TTL 清扫（logs/events 每规则保留最近 100 条 + 30 天）。"
            } else {
                "gate_result=delivered 即已注入本会话；dropped_* 是被闸丢弃的原因；全量载荷在 record_path 文件里（read_file 可读）。"
            },
        }))
        .map_err(|e| format!("serialize failed: {e}"))
    }
}

/// list 行的 watch 简态（按 kind 分派关键字段；webhook 回显 token——
/// 会话压缩后 token 可回查，与 add 回执同信任级）。
fn watch_summary(r: &EventRule) -> serde_json::Value {
    match r.watch.kind.as_str() {
        "fs" => serde_json::json!({
            "path": r.watch.path.display().to_string(),
            "glob": r.watch.glob,
            "content_pattern": r.watch.content_pattern,
        }),
        "webhook" => serde_json::json!({
            "token": r.watch.token,
            "callback_path": format!("{WEBHOOK_ENDPOINT_PATH}{}", r.watch.token.as_deref().unwrap_or("")),
        }),
        "proc" => serde_json::json!({
            "job_id": r.watch.job_id,
            "pattern": r.watch.pattern,
            "notify_start": r.watch.notify_start,
        }),
        other => serde_json::json!({ "kind": other }),
    }
}

#[cfg(all(test, feature = "events"))]
mod tests;
