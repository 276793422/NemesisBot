//! 「总是允许」规则表：`{op, pattern, action: "allow"}` 持久化在
//! `<workspace>/config/approval_rules.json`（[`resolve_rules_path`]）；
//! 任务内规则额外带 `scope`（#40 任务粒度回收：审批卡「🧷 本任务内允许」
//! 写入，仅该会话命中，会话删除/集群任务终态经 [`purge_rules_for_scope`]
//! 摘除）。
//! auditor 命中 require_approval 时先查本表，命中（且层级安全门放行）则
//! 自动放行并在审计事件标注 `auto_by_rule`；审批卡「总是允许」按钮
//! respond 时写入规则。读取走 `nemesis_config::HotReloader` 热载（模式照
//! commands）——本模块只提供加载/保存/匹配纯函数，装载与消费在
//! auditor（查）与 web_approval（写）。
//!
//! pattern 形态：exec 类操作（process_exec/process_spawn）用
//! `reduce_command` 归约前缀（`cargo test *`），其余操作用完整 target
//! 精确匹配。层级安全：**CRITICAL 操作规则不生效**（永远人工）——唯一
//! 豁免是 `process_exec`（前缀 pattern 本身就是作用域，这正是本机制的
//! 存在意义；`cargo test` 批准 always → `cargo test --release` 自动放行、
//! `cargo publish` 不放行，即验收）。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::command_arity::reduce_command;

/// 一条审批记忆规则。`action` 目前只有 `allow`（deny 没有记忆意义——
/// deny 的记忆就是再次弹卡）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ApprovalRule {
    /// 操作类型（`process_exec` / `file_write` /...，与
    /// `OperationRequest.op_type` 字符串一致）。
    pub op: String,
    /// 匹配 pattern：exec 类为归约前缀（`cargo test *`），其余为完整
    /// target 精确串。
    pub pattern: String,
    /// 动作，v1 恒为 `allow`。
    pub action: String,
    /// 写入时刻（RFC3339，诊断用）。
    pub created_at: String,
    /// 作用域（任务粒度回收）：`None` = 全局规则（旧行为，任意会话
    /// 命中）；`Some(session_key)` = 任务内规则（仅该会话命中；会话删除
    /// [`purge_rules_for_scope`] 与集群 worker 任务终态即时摘除——集群
    /// 会话键（`board:{n}` 等确定性派生）有跨任务复用形态，残留会把
    /// 前任的授权泄漏给下一任）。serde 缺键 = None（存量规则文件零迁移）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// exec 类操作：target 是命令行，pattern 走归约。
fn is_command_op(op: &str) -> bool {
    op == "process_exec" || op == "process_spawn"
}

/// 安装类操作（装代码进系统）：target 是来源目录/URL，不是载荷内容——
/// 同一 target 明天可以放进不同 sha 的载荷，「目录记忆」对装任意代码
/// 天然不安全（复查 #12）。
fn is_install_op(op: &str) -> bool {
    op == "plugins.install" || op == "skills.install"
}

/// 由操作 + target 生成规则 pattern（统一定义：写入侧与展示侧都用它）。
///
/// exec 类 → 归约前缀且**恒带 ` *`**（`cargo test --release` →
/// `cargo test *`；`cargo publish` 归约后无参数也补 ` *`——「总是允许」
/// 的意图是「这条命令 + 任意参数」，退化为精确串就丢了前缀粒度；
/// [`matches_rule`] 对带 ` *` 的 pattern 做 token 前缀匹配，裸命令照常
/// 命中，无回退损失）。归约结果为空 → 空串（不构成规则——空 token 前缀
/// 若带 ` *` 会变成全放行，绝不产生），两种来源：target 全是透明前缀
/// （`FOO=1`）；**不透明包装器头**（`env -S "git push --force"`——内层
/// 命令不可见，派生 `env *` 包装级通配 = 一次批准罩住包装器下的一切）。
/// **复合命令**（顶层 `&&`/`||`/`;`/`|`/`&` 多段）→ 空串：单一前缀
/// pattern 表达不了「全段命中」语义（`cd *` 罩不住 `cd x && rm -rf y`
/// 的删除段），宁拒绝写规则不放宽——CMD-12。
/// 其余 → 完整 target（精确匹配）；空 target → 空串（不构成规则）。
pub fn pattern_for(op: &str, target: &str) -> String {
    let target = target.trim();
    if target.is_empty() {
        return String::new();
    }
    if is_command_op(op) {
        if crate::command_arity::command_segments(target).len() > 1 {
            return String::new();
        }
        let reduced = reduce_command(target);
        if reduced.is_empty() {
            return String::new();
        }
        if reduced.ends_with(" *") {
            reduced
        } else {
            format!("{} *", reduced)
        }
    } else {
        target.to_string()
    }
}

/// 层级安全门：该 (op, risk) 组合是否允许规则自动放行/写规则。
///
/// 非 CRITICAL 一律允许；CRITICAL 只有 `process_exec` 豁免（前缀 pattern
/// 自带作用域）；**安装类永不入规则**（消费侧 find_auto_allow 已对
/// plugins.install/skills.install 摘除，本门再拒绝写入侧——双向夹死，
/// 历史遗留 install 规则成为死信）。`risk` 是 `DangerLevel` 的字符串形态
/// （`CRITICAL` 等），与审批卡/pending 条目里的字符串同源。
pub fn rule_permitted_for(op: &str, risk: &str) -> bool {
    if is_install_op(op) {
        return false;
    }
    risk != "CRITICAL" || is_command_op(op)
}

/// 规则是否命中 (op, target)。
///
/// - op 必须相等；
/// - pattern 以 ` *` 结尾 → token 前缀匹配（`cargo test *` 命中
///   `cargo test` 与 `cargo test --release`，不命中 `cargo publish`）；
///   **B26 读侧臂**：命令段含敏感 flag（[`command_arity::SENSITIVE_FLAGS`])
///   而 pattern 前缀不含 → 不命中（重新审批）——破坏力升级维度必须是
///   pattern 的显式组成部分，存量粗 pattern 对 flag 命令自动失效；
///   exec 类操作额外要求**复合命令全段命中**（CMD-12）：`cd *` 不得
///   罩住 `cd /tmp && rm -rf y` 的删除段——按顶层段切分后逐段做
///   token 前缀匹配，任一段不命中即不放行；存量时期按旧语义写入的
///   复合来源规则随之自然失效（对复合命令重新弹卡，安全方向收紧）；
///   **逐段剥透明前缀**（闭环-13，与写侧归约端同语义；复核批扩展到
///   透传包装器 `env`/`nice`/`nohup`/`time`/`command`/`exec`/`call`）：
///   `pattern_for`/`reduce_command` 产出的 pattern 永无透明前缀，读侧
///   不剥则 `FOO=1 cargo test`、`nohup cargo test` 永远弹卡——ABAC 侧
///   （auditor）已剥，两侧不一致 = ABAC 放行、审批记忆不放行的重复
///   打扰；**不透明包装器头**（`env -S …`）任何规则不命中；
/// - 其余 → exec 类 token 向量相等（pattern 侧 tokenize、target 侧
///   tokenize+剥透明前缀——：与写侧归约同源，引号/多余空白两侧归一；
///   非 exec 类 target 是路径/URL，精确相等）；
/// - 手写裸 `*` pattern 永不命中（防规则文件被改成全放行）。
pub fn matches_rule(rule_op: &str, rule_pattern: &str, op: &str, target: &str) -> bool {
    if rule_op != op || rule_pattern.is_empty() || target.is_empty() {
        return false;
    }
    if rule_pattern == "*" {
        return false;
    }
    // 不透明包装器头（`env -S …`：透传包装器 + 选项不可解析）：内层命令
    // 对静态分析不可见，**任何**记忆规则不命中（存量包装头规则 `env *`
    // 也一样）——与写侧 `reduce_command` 返回空串、auditor 不透明闸
    // （policy `opaque_wrapper`）三处同判。
    if is_command_op(rule_op) && crate::command_arity::has_opaque_wrapper(target) {
        return false;
    }
    match rule_pattern.strip_suffix(" *") {
        Some(prefix) => {
            // 空 token 前缀（手写退化 pattern ` *`）= 全放行，与裸 `*` 同罪。
            let prefix_tokens = crate::command_arity::tokenize_command(prefix);
            if prefix_tokens.is_empty() {
                return false;
            }
            let prefix_hits = |seg: &str| {
                // tokenize 之后剥 env 头（[`strip_env_tokens`]）——
                // 在原串上剥会漏引号形 env 头（`"FOO=1" cargo test`），
                // 写侧归约剥了读侧没剥 = 规则永远弹卡。
                let seg_tokens_v = crate::command_arity::tokenize_command(seg);
                let seg_tokens = crate::command_arity::strip_env_tokens(&seg_tokens_v);
                // 读侧臂：命令含敏感 flag 而 pattern 前缀不含该
                // flag → 不命中（走重新审批）。原始洞：批准不含 flag 的
                // `git push origin main` 产出的存量粗 pattern
                // `git push *`，不再放行后续 `git push origin main
                // --force`。收紧方向安全（只可能更严），存量规则不改写；
                // flag 命名真相源与写侧细化共用
                // [`command_arity::SENSITIVE_FLAGS`]。
                if crate::command_arity::sensitive_flags_in(seg_tokens)
                    .iter()
                    .any(|f| !prefix_tokens.iter().any(|p| p == f))
                {
                    return false;
                }
                seg_tokens.len() >= prefix_tokens.len()
                    && seg_tokens
                        .iter()
                        .zip(prefix_tokens.iter())
                        .all(|(t, p)| t == p)
            };
            if is_command_op(rule_op) {
                // CMD-12：全段命中才放（`cd *` 不罩 `cd x && rm y`）；
                // 逐段剥 env 头（`FOO=1 cargo test` → `cargo test`）。
                let segments = crate::command_arity::command_segments(target);
                !segments.is_empty() && segments.iter().all(|seg| prefix_hits(seg))
            } else {
                // 非 exec 类手写 ` *` pattern：维持整串 token 前缀（旧语义）。
                prefix_hits(target)
            }
        }
        None => {
            if is_command_op(rule_op) {
                // token 向量比较（写侧归约 = tokenize+剥 env+join，
                // 手写 pattern 侧只 tokenize 不剥——引号/多余空白两侧归一，
                // env 头剥离与写侧同源）。
                let pattern_tokens = crate::command_arity::tokenize_command(rule_pattern);
                let target_tokens_v = crate::command_arity::tokenize_command(target);
                let target_tokens = crate::command_arity::strip_env_tokens(&target_tokens_v);
                pattern_tokens == target_tokens
            } else {
                rule_pattern == target
            }
        }
    }
}

/// 查第一条可自动放行的命中规则（层级安全门不过 → None）。
///
/// 作用域匹配：全局规则（`scope: None`）任意会话命中（含无会话
/// 上下文——cron 等幂面）；任务内规则（`scope: Some(s)`）仅当
/// `session == Some(s)` 命中，session 缺席/为空（无会话可挂）永不命中
/// ——作用域收窄方向安全。两遍扫描：任务内规则优先（更具体的意图先落
/// 审计标记），无命中再退全局——与「规则表 → 会话放行 → 免打扰 → 人工卡」
/// 的具体度递减阶梯同构。
pub fn find_auto_allow_rule<'a>(
    rules: &'a [ApprovalRule],
    op: &str,
    target: &str,
    risk: &str,
    session: Option<&str>,
) -> Option<&'a ApprovalRule> {
    if !rule_permitted_for(op, risk) {
        return None;
    }
    let hit =
        |r: &'a ApprovalRule| r.action == "allow" && matches_rule(&r.op, &r.pattern, op, target);
    let scoped = session.and_then(|s| {
        rules
            .iter()
            .find(|r| r.scope.as_deref() == Some(s) && hit(r))
    });
    scoped.or_else(|| rules.iter().find(|r| r.scope.is_none() && hit(r)))
}

/// upsert 一条规则：同 (op, pattern, scope) 已存在则只刷新 created_at。
/// 返回是否发生变更（新插入或刷新）。
pub fn upsert_rule(
    rules: &mut Vec<ApprovalRule>,
    op: &str,
    pattern: &str,
    scope: Option<&str>,
) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let now = chrono::Local::now().to_rfc3339();
    if let Some(existing) = rules
        .iter_mut()
        .find(|r| r.op == op && r.pattern == pattern && r.scope.as_deref() == scope)
    {
        if existing.created_at != now {
            existing.created_at = now;
        }
        return true;
    }
    rules.push(ApprovalRule {
        op: op.to_string(),
        pattern: pattern.to_string(),
        action: "allow".to_string(),
        created_at: now,
        scope: scope.map(str::to_string),
    });
    true
}

/// `<workspace>/config/approval_rules.json`——路径真相源在 nemesis-path
/// （[`nemesis_path::resolve_approval_rules_path_in_workspace`]，CLI/WSAPI
/// 消费方不经 security feature 也能解析同一路径）。
pub fn resolve_rules_path_in_workspace(workspace: &Path) -> std::path::PathBuf {
    nemesis_path::resolve_approval_rules_path_in_workspace(workspace)
}

/// 热载加载函数（HotReloader `load` 签名）：文件缺失 → 空表；解析失败 →
/// 空表 + warn（HotReloader 从不 surface 加载错误，坏文件不炸网关）。
pub fn load_rules(path: &Path) -> Vec<ApprovalRule> {
    let raw = match nemesis_utils::fsutil::read_config_string(path) {
        Ok(raw) => raw,
        Err(_) => return Vec::new(), // 缺失 = 从未写过，常态
    };
    match serde_json::from_str::<Vec<ApprovalRule>>(&raw) {
        Ok(rules) => rules,
        Err(e) => {
            tracing::warn!(
                "[ApprovalRules] malformed rules file {}: {} — treating as empty",
                path.display(),
                e
            );
            Vec::new()
        }
    }
}

/// 保存规则表到磁盘（pretty JSON；目录不存在自动创建）。
pub fn save_rules(path: &Path, rules: &[ApprovalRule]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create rules dir {}: {}", parent.display(), e))?;
    }
    let raw = serde_json::to_string_pretty(rules).map_err(|e| format!("serialize rules: {}", e))?;
    // 统一原子写入（审批规则表是安全配置，半截文件 = 规则集损坏）
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), raw.as_bytes(), 0o600)
        .map_err(|e| format!("write rules {}: {e}", path.display()))
}

/// 规则落盘进程级串行闸（「总是允许」写入与免打扰集群来源持久化
/// 双写者共用——防 read-modify-write 交错 last-write-wins 丢规则）。
static RULES_WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 层级安全门 + pattern 生成 + upsert + save **单一收口**（「总是允许」
/// 与免打扰集群来源持久化共用——写入语义单点，web_approval 的
/// save_always_rule 与 auditor auto-approve 都走这里）。config 家族写
/// 串行锁在此叠加：approval_rules.json 的另一写者（security.approvals
/// .clear）持 config_write_lock——双写者互斥（同类横扫四期）。
/// 锁序单向 RULES_WRITE_LOCK → config_write_lock，无环。
///
/// 返回 `Some(pattern)` = 已落盘；`Ok(None)` = 层级门不过（CRITICAL 仅
/// process_exec 豁免 + 安装类永不入规则），调用方 warn 忽略；`Err` = 写盘
/// 失败（调用方裁决是否影响主流程—— 主流程批准已生效不回滚，同）。
/// `scope`：`None` = 全局规则（旧行为）；`Some(session_key)` =
/// 任务内规则（仅该会话命中，会话删除/任务终态即摘）。
pub fn persist_auto_allow_rule(
    path: &Path,
    operation: &str,
    target: &str,
    risk_level: &str,
    scope: Option<&str>,
) -> Result<Option<String>, String> {
    if !rule_permitted_for(operation, risk_level) {
        return Ok(None);
    }
    let pattern = pattern_for(operation, target);
    if pattern.is_empty() {
        if is_command_op(operation)
            && crate::command_arity::command_segments(target.trim()).len() > 1
        {
            // CMD-12：复合命令不构成前缀规则（单一 pattern 罩不住全段）。
            return Err(
                "compound command cannot form a prefix rule (top-level `&&`/`||`/`;`/`|`); \
                 approve this instance without \"always\", or split the command"
                    .to_string(),
            );
        }
        return Err(format!(
            "cannot derive approval pattern from {operation} target"
        ));
    }
    let _w = RULES_WRITE_LOCK.lock();
    // 叠加 config 家族写串行锁（与 approvals.clear 互斥；锁序见函数头）。
    let _cfg_serial = nemesis_config::config_write_lock();
    let mut stored = load_rules(path);
    upsert_rule(&mut stored, operation, &pattern, scope);
    save_rules(path, &stored)?;
    Ok(Some(pattern))
}

/// 按作用域摘除全部任务内规则（#40 任务粒度回收：会话删除级联 +
/// 集群 worker 任务终态共用）。scope = 会话键（`web:<id>` / 集群复合键
/// `board:{n}` 等）。返回摘除条数（0 = 无此作用域规则，不写盘）。
/// 空作用域串诚实返回 0（无会话键的 scoped 规则本就不该存在）。
/// 锁序与写路径一致：RULES_WRITE_LOCK → config_write_lock。
pub fn purge_rules_for_scope(path: &Path, scope: &str) -> Result<usize, String> {
    if scope.is_empty() {
        return Ok(0);
    }
    let _w = RULES_WRITE_LOCK.lock();
    let _cfg_serial = nemesis_config::config_write_lock();
    let mut stored = load_rules(path);
    let before = stored.len();
    stored.retain(|r| r.scope.as_deref() != Some(scope));
    let removed = before - stored.len();
    if removed > 0 {
        save_rules(path, &stored)?;
    }
    Ok(removed)
}

/// 人工规则管理（Dashboard SecurityView 审批规则表单）：显式 upsert 一条
/// 规则。与 [`persist_auto_allow_rule`] 的差异：pattern 由用户给出（不走
/// target 归约），但仍过安装类闸 + 危级静态闸——[`crate::types::
/// danger_level_of_slug`] 对未知 op fail-closed 判 CRITICAL，只有 exec 类
/// 可豁免（与匹配侧 [`find_auto_allow_rule`] 同一门）：不过门的条目是
/// **死条目**（匹配侧永不放行），写入侧 loud 拒绝。读侧死形态（裸 `*` /
/// 空 token 前缀 ` *` / exec 复合 pattern）同样拒绝——[`matches_rule`]
/// 对它们永不命中。锁序与写路径一致：RULES_WRITE_LOCK → config_write_lock。
///
/// 返回落盘的 pattern（trim 后）；`Err` = 校验拒绝或写盘失败。
pub fn upsert_manual_rule(
    path: &Path,
    op: &str,
    pattern: &str,
    action: &str,
) -> Result<String, String> {
    let op = op.trim();
    let pattern = pattern.trim();
    if op.is_empty() {
        return Err("op is empty".to_string());
    }
    if pattern.is_empty() {
        return Err("pattern is empty".to_string());
    }
    // v1 语义：规则表只有 allow（deny 的记忆就是再次弹卡）。
    if action != "allow" {
        return Err(format!(
            "unsupported action '{}': v1 rules are allow-only",
            action
        ));
    }
    if is_install_op(op) {
        return Err(format!(
            "install op '{}' never enters the rule table (the remembered directory is not the payload)",
            op
        ));
    }
    let risk = crate::types::danger_level_of_slug(op);
    if !rule_permitted_for(op, &risk) {
        return Err(format!(
            "rule for '{}' is inert: {} operations always stay manual (only exec ops are exempt)",
            op, risk
        ));
    }
    // 读侧死形态预防：matches_rule 对这些 pattern 永不命中。
    let dead_star = pattern == "*"
        || (pattern.ends_with(" *")
            && crate::command_arity::tokenize_command(
                pattern.strip_suffix(" *").unwrap_or_default(),
            )
            .is_empty());
    if dead_star {
        return Err(format!(
            "pattern '{}' can never match (catch-all forms are rejected)",
            pattern
        ));
    }
    if is_command_op(op) && crate::command_arity::command_segments(pattern).len() > 1 {
        // 复合 pattern 无单一语义（CMD-12 同族）：分段匹配作用在 target 侧。
        return Err(
            "compound pattern is not supported: use single-segment prefix rules".to_string(),
        );
    }
    let _w = RULES_WRITE_LOCK.lock();
    let _cfg_serial = nemesis_config::config_write_lock();
    let mut stored = load_rules(path);
    // 人工表单 v1 只产全局规则（任务内规则唯一来源 = 审批卡「本任务内
    // 允许」，scope 由服务端从 entry.session_key 派生，无手工形态）。
    upsert_rule(&mut stored, op, pattern, None);
    save_rules(path, &stored)?;
    Ok(pattern.to_string())
}

/// 人工删除规则（Dashboard SecurityView 行级删除）：按 (op, pattern, scope)
/// 精确移除——任务内规则（`scope: Some(s)`）与全局规则是不同身份，删全局
/// 不动任务内、反之亦然。返回移除条数（0 = 无此规则，诚实上报不报错、
/// 不写盘）。
pub fn remove_manual_rule(
    path: &Path,
    op: &str,
    pattern: &str,
    scope: Option<&str>,
) -> Result<usize, String> {
    let op = op.trim();
    let pattern = pattern.trim();
    let _w = RULES_WRITE_LOCK.lock();
    let _cfg_serial = nemesis_config::config_write_lock();
    let mut stored = load_rules(path);
    let before = stored.len();
    stored.retain(|r| !(r.op == op && r.pattern == pattern && r.scope.as_deref() == scope));
    let removed = before - stored.len();
    if removed > 0 {
        save_rules(path, &stored)?;
    }
    Ok(removed)
}

#[cfg(test)]
mod b26_flag_tests;
#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
