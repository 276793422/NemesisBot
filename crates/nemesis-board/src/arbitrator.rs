//! Swarm：定向投递裁决器（master 侧纯逻辑，无集群依赖）。
//!
//! 裁决语义（impl-plan）：新消息落库后决定「唤醒了谁 / 跳过了谁 /
//! 为什么」，投递链路可审计：
//! - ① `@name` / `@node-id` 精准点名（id/name 均可，大小写不敏感）→ 定点投递；
//! - ② `@role:qa` 点名角色 → 该角色**全部**在线节点投递（点名角色=该角色都该知道）；
//! - ②' `@all` 群发（goal）→ 全部在线其他节点投递（离线 skip，board.sync 补拉兜底；
//!   发送者本人排除；额度三闸照常逐节点扣减）；
//! - ③ 频道消息无 @ → 只投主持人（master 本地直调 run_direct 裁决）；
//! - ④ issue 评论无 @ → 投该 issue 指派节点。
//!
//! 在线 → wake.post；离线 → 跳过（board.sync 补拉兜底），跳过决策带原因
//! 进 `WakePlan.skipped`。投递语义 ≠ 派活语义：这里不选「谁干活」，只决定
//! 「谁被叫回来看」。
//!
//! 节点表由调用方投影（在线 peers → [`NodeCandidate`]），本模块只做纯
//! 解析与匹配——单测零依赖。

/// 参与裁决的节点快照（调用方从集群节点表投影；含离线节点——离线目标要
/// 出现在 skipped 里而不是凭空消失）。
#[derive(Debug, Clone, PartialEq)]
pub struct NodeCandidate {
    pub id: String,
    pub name: String,
    /// 拓扑角色（coordinator/worker；小写比较）。
    pub role: String,
    /// 功能类别（qa/dev/general/...；@role: 匹配同时看本字段与 [`Self::role`]
    /// ——集群里功能性角色落 category，拓扑角色落 role，点名任意一个都该
    /// 命中）。
    pub category: String,
    pub online: bool,
}

/// 裁决输入：一条新落库的讨论消息。
#[derive(Debug, Clone)]
pub struct WakeInput<'a> {
    /// [`crate::models:thread_kind`] 词表（issue / channel）。
    pub thread_kind: &'a str,
    /// 消息原文（@ 解析的对象）。
    pub content: &'a str,
    /// 发送者节点 id（不唤醒自己；人类发送者不受此限）。
    pub sender_id: &'a str,
    /// 规则④：issue 指派节点 id（None / 空 = 未指派）。
    pub issue_assignee: Option<&'a str>,
    /// 规则③：主持人节点 id（master 本尊）。
    pub moderator_id: &'a str,
}

/// 跳过记录（审计：为什么没被唤醒）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipRecord {
    pub node_id: String,
    /// offline / sender / not_found / no_assignee / not_moderator
    pub reason: &'static str,
}

/// 裁决结果：唤醒计划。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WakePlan {
    /// 待 wake.post 的在线节点 id（按解析顺序去重）。
    pub targets: Vec<String>,
    /// 跳过决策（离线/发送者本人/点名未命中/无指派）。
    pub skipped: Vec<SkipRecord>,
    /// 规则③命中：无 @ 频道消息 → master 本地直调裁决器 agent。
    pub to_moderator: bool,
}

/// 提取消息中的 @ 点名 token（`@xxx` / `@role:yyy`）。
/// 识别边界：@ 后取连续的非空白字符；前一字符是字母/数字/下划线（Unicode
/// 语义，中文也算）时按邮箱形态排除——「中文@名字」**不**算点名（发送时
/// 空格分隔是正常用法，见邮箱守卫行内注释）。
fn extract_mentions(content: &str) -> Vec<String> {
    extract_mentions_with_roster(content, &[])
}

/// 同 [`extract_mentions`]，但先对 `names`（节点 id/name 名册）做**最长前缀
/// 匹配**——名字含空格（如 "Product Manager"）也能被 `@Product Manager`
/// 整体点名。现行非空白 token 解析作为回落（@all / @role:qa / 单词名零变化）。
///
/// 匹配纪律：
/// - 大小写不敏感；名册按长度降序尝试（"Product Manager" 优先于 "Product"）；
/// - 名字后必须是词边界（串尾 / 空白 / 标点，非字母数字下划线）——防
///   "Manager" 咬住 "@Managerial" 的部分词误配；
/// - 命中即把**名册原 名**作为 token（canonical，大小写归调用方比较）。
///
/// 已知边界：`mentions_node`（worker sync 兜底过滤）只传本节点 id/name，
/// 若另有一节点名恰为本节点名的词边界前缀（"Product" vs "Product
/// Manager"），兜底过滤可能多唤醒一个——master 权威裁决（全名册最长匹配）
/// 不受影响，多醒的一方只是多一轮讨论判断。
pub(crate) fn extract_mentions_with_roster(content: &str, names: &[&str]) -> Vec<String> {
    let mut roster: Vec<&str> = names.iter().copied().filter(|n| !n.is_empty()).collect();
    roster.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    let mut out = Vec::new();
    for (i, _) in content.match_indices('@') {
        // 排除邮箱形态（前一字符是字母/数字时不当作点名——如 a@b.com）。
        if i > 0 {
            let prev = content[..i].chars().next_back().unwrap_or(' ');
            if prev.is_alphanumeric() || prev == '_' {
                continue;
            }
        }
        let rest = &content[i + 1..];
        // 名册最长匹配：字节级 ASCII 大小写不敏感前缀比较（非 ASCII 名按
        // 字节恒等），名字吃到词边界才算命中。
        let hit = roster.iter().find(|n| {
            let nb = n.as_bytes();
            let rb = rest.as_bytes();
            rb.len() >= nb.len()
                && rb[..nb.len()].eq_ignore_ascii_case(nb)
                && match rest.get(nb.len()..) {
                    None => true, // 名字吃到串尾
                    Some(tail) => match tail.chars().next() {
                        None => true,
                        Some(c) => !(c.is_alphanumeric() || c == '_'),
                    },
                }
        });
        if let Some(name) = hit {
            out.push((*name).to_string());
            continue;
        }
        let token: String = rest
            .chars()
            // ASCII 常见标点同为 token 终止符——
            // `@role:qa, 请查看` / `@all, 集合` 此前把 `,` 吃进 token
            // （"role:qa," / "all,"），@all/@role: 精确比对落空静默
            // not_found 不唤醒（roster 形态有词边界不受影响，同源语义
            // 漂移）。`:` 不终止（@role: 的分隔符依赖它）；roster 形态
            // 在此前缀匹配已 continue，token 只服务 @all/@role:/未知名，
            // 名内含 `.` 的 roster 名不受影响。
            .take_while(|c| {
                !(c.is_whitespace()
                    || matches!(c, '，' | '。' | '、' | ',' | ';' | '!' | '?' | '.'))
            })
            .collect();
        if !token.is_empty() {
            out.push(token);
        }
    }
    out
}

/// `role:` 语法前缀剥离（ASCII 大小写不敏感——匹配纪律「大小写不敏感」
/// 对语法前缀同样适用：`@Role:QA` 此前前缀匹配失败落 id/name 精确分支
/// → not_found 静默不唤醒，与 `@NODE-B` 能命中大写 id 不一致
/// （BUG-20261121-011）；值侧本来就走 to_lowercase 比较，后缀大小写
/// 两种形态行为一致）。
fn strip_role_prefix(token: &str) -> Option<&str> {
    let (prefix, value) = token.split_once(':')?;
    prefix.eq_ignore_ascii_case("role").then_some(value)
}

/// 这条消息是否点名了该节点（规则①同源匹配：@id / @name，大小写不敏感）。
/// `@role:x` 角色点名按规则②语义判定：x 匹配该节点的拓扑角色或功能类别
/// 也算点名（master fan-out 时节点离线 → skip → board.sync 补拉靠这里兜住
/// 「@role:qa 我在场却没被唤醒」的缺口）。
/// `@all` 群发（goal）：任意节点都算被点名——在线者即时 wake，离线者
/// 经 board.sync 补拉兜底（本函数正是 sync 过滤的同源匹配）。
///
/// worker 侧 board.sync 过滤与 master 裁决共用同一匹配语义。
pub fn mentions_node(
    content: &str,
    node_id: &str,
    node_name: &str,
    node_role: &str,
    node_category: &str,
) -> bool {
    // 名册 = 本节点 id/name（含空格名可被 @整体点名 整体命中，见
    // extract_mentions_with_roster 的已知边界注）。
    let roster = [node_id, node_name];
    extract_mentions_with_roster(content, &roster)
        .iter()
        .any(|t| {
            if let Some(role) = strip_role_prefix(t) {
                let role_lc = role.to_lowercase();
                !role_lc.is_empty()
                    && (node_role.to_lowercase() == role_lc
                        || node_category.to_lowercase() == role_lc)
            } else {
                let t_lc = t.to_lowercase();
                if t_lc == "all" {
                    return true; // @all：群发语义，任意节点命中。
                }
                t_lc == node_id.to_lowercase() || t_lc == node_name.to_lowercase()
            }
        })
}

/// 消息里有没有任何 @ 点名（master 侧决定 wake 事件标签用：
/// 无 @ + issue 指派 → assignee_comment，否则 mention）。
pub fn has_mentions(content: &str) -> bool {
    !extract_mentions(content).is_empty()
}

/// 裁决入口：解析 @ 并按四规则产出唤醒计划。
pub fn resolve_wake_targets(input: &WakeInput<'_>, nodes: &[NodeCandidate]) -> WakePlan {
    // 名册 = 全部节点 id+name（含空格名可被 @整体点名 整体命中）。
    let roster: Vec<&str> = nodes
        .iter()
        .flat_map(|n| [n.id.as_str(), n.name.as_str()])
        .collect();
    let mentions = extract_mentions_with_roster(input.content, &roster);
    let mut plan = WakePlan::default();

    if mentions.is_empty() {
        // 无 @：按线程种类走规则③/④。
        if input.thread_kind == crate::models::thread_kind::CHANNEL {
            // 主持人总在本地（master 本尊），不算离线目标。
            plan.to_moderator = true;
        } else {
            // issue 评论：投指派节点。
            match input.issue_assignee.filter(|s| !s.is_empty()) {
                Some(assignee) => {
                    match nodes.iter().find(|n| n.id == assignee) {
                        Some(node) => {
                            if node.id == input.sender_id {
                                // 指派节点即发送者本人（worker 在自己被派
                                // 的单上发进度/交付评论）——同 push_target_or_skip
                                // 语义排除，否则 worker 被自己的消息唤醒，
                                // 自问自答循环烧额度。人类发送者 id 不在节
                                // 点表，天然不受影响。
                                plan.skipped.push(SkipRecord {
                                    node_id: assignee.to_string(),
                                    reason: "sender",
                                });
                            } else if node.online {
                                plan.targets.push(assignee.to_string());
                            } else {
                                plan.skipped.push(SkipRecord {
                                    node_id: assignee.to_string(),
                                    reason: "offline",
                                });
                            }
                        }
                        // 指派 id 不在节点表（未发现/已移除）——诚实记录。
                        None => plan.skipped.push(SkipRecord {
                            node_id: assignee.to_string(),
                            reason: "not_found",
                        }),
                    }
                }
                None => plan.skipped.push(SkipRecord {
                    node_id: "(issue)".to_string(),
                    reason: "no_assignee",
                }),
            }
        }
        return plan;
    }

    // 有 @：规则①②可混用（"@node-b @role:qa" = 并集），按解析顺序去重。
    for token in &mentions {
        if let Some(role) = strip_role_prefix(token) {
            let role_lc = role.to_lowercase();
            if role_lc.is_empty() {
                plan.skipped.push(SkipRecord {
                    node_id: format!("@{token}"),
                    reason: "not_found",
                });
                continue;
            }
            let mut matched = false;
            for node in nodes {
                if node.role.to_lowercase() == role_lc || node.category.to_lowercase() == role_lc {
                    matched = true;
                    push_target_or_skip(&mut plan, node, input.sender_id);
                }
            }
            if !matched {
                plan.skipped.push(SkipRecord {
                    node_id: format!("@{token}"),
                    reason: "not_found",
                });
            }
        } else if token.to_lowercase() == "all" {
            // @all 群发（goal /，计入）：唤醒全部在线其他节点；
            // 离线节点 → skipped(offline)，board.sync 补拉兜底。发送者本人
            // 由 push_target_or_skip 统一排除。额度三闸照常逐节点扣减。
            for node in nodes {
                push_target_or_skip(&mut plan, node, input.sender_id);
            }
        } else {
            // 规则①：id 或 name 精确匹配（大小写不敏感）。
            let token_lc = token.to_lowercase();
            match nodes
                .iter()
                .find(|n| n.id.to_lowercase() == token_lc || n.name.to_lowercase() == token_lc)
            {
                Some(node) => push_target_or_skip(&mut plan, node, input.sender_id),
                None => plan.skipped.push(SkipRecord {
                    node_id: format!("@{token}"),
                    reason: "not_found",
                }),
            }
        }
    }
    plan
}

/// 单目标落计划：去重、跳过发送者本人、离线进 skipped。
fn push_target_or_skip(plan: &mut WakePlan, node: &NodeCandidate, sender_id: &str) {
    if plan.targets.iter().any(|t| t == &node.id)
        || plan.skipped.iter().any(|s| s.node_id == node.id)
    {
        return; // 已处理过（@ 多次点名同一节点）。
    }
    if node.id == sender_id {
        plan.skipped.push(SkipRecord {
            node_id: node.id.clone(),
            reason: "sender",
        });
        return;
    }
    if node.online {
        plan.targets.push(node.id.clone());
    } else {
        plan.skipped.push(SkipRecord {
            node_id: node.id.clone(),
            reason: "offline",
        });
    }
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
