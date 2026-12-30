//! 会话维护：SessionMaintenance/parse_maintenance_command、parse_user_dispatch、build_dispatch_snapshot_messages、handle_maintenance、process_user_dispatch、clear_session。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// 会话维护命令种类（`/compact` 手动压缩 / `/clear` 清空会话）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMaintenance {
    /// 手动 compaction：推进摘要覆盖、收缩逐字尾巴（`force_compression`）。
    Compact,
    /// 清空会话历史（chat_log 截断 + SessionStore 清除，key 保留可用）。
    Clear,
    /// 行动代理撤销一等动词：回退上一用户轮（对话截断 +
    /// 文件还原到该轮开始前的 checkpoint 态，`rewind_last_turn`）。
    Undo,
}

/// parse a session-maintenance slash command (`/compact` / `/clear`).
/// Returns (kind, pending receipt). Extra args are ignored (no-arg commands);
/// `None` for anything else — the caller falls through to normal handling.
pub(crate) fn parse_maintenance_command(content: &str) -> Option<(SessionMaintenance, String)> {
    let name = content.split_whitespace().next()?;
    match name {
        "/compact" => Some((SessionMaintenance::Compact, "⏳ 正在压缩会话…".to_string())),
        "/clear" => Some((SessionMaintenance::Clear, "⏳ 正在清空会话…".to_string())),
        // 撤销一等动词（感知层）：与 /compact 同款首词法（首词命中即
        // 接管，尾随参数忽略）——「撤销」「撤销 一下」都算，连写「撤销一下」
        // 不算（落普通轮由 agent 自行理解）。
        "撤销" | "/undo" => Some((SessionMaintenance::Undo, "⏳ 正在撤销上一轮…".to_string())),
        _ => None,
    }
}

/// (devtool-upgrade): 用户直发远程编码任务派发语法——
/// `/build <task> repo:<node>`（`/plan` 前缀同接受）。
///
/// 解析规则（可预测优先）：
/// - 前缀必须是 `/build ` 或 `/plan `（带参数形态）；裸 `/build`（模式
///   切换）因无尾随空格天然不匹配，互不干扰；
/// - 目标节点 = **最后一个** `repo:` 前缀的空白分隔 token；其余部分为
///   任务文本；
/// - 任务文本为空 / 无 `repo:` token / token 后为空 → `None`（落普通轮，
///   不猜不做）。
///
/// 返回 (task_text, node_id)。
pub(crate) fn parse_user_dispatch(content: &str) -> Option<(String, String)> {
    let trimmed = content.trim();
    let rest = trimmed
        .strip_prefix("/build ")
        .or_else(|| trimmed.strip_prefix("/plan "))?
        .trim();
    if rest.is_empty() {
        return None;
    }
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    let last = tokens.last()?;
    let node_id = last.strip_prefix("repo:").filter(|s| !s.is_empty())?;
    let task_text = tokens[..tokens.len() - 1].join(" ");
    if task_text.is_empty() {
        return None;
    }
    Some((task_text, node_id.to_string()))
}

/// 构造用户直派发的自足续行快照消息。
///
/// 与 LLM 发起 `cluster_rpc` 的 `__ASYNC__` 路径同构，但快照不来自
/// instance 历史（用户派发没有 LLM 轮），而是直接合成最小合法序列：
/// `[user(任务文本), assistant(tool_calls: [同一 tc_id])]`。完成回调到达时
/// `merge_real_tool_result` 找不到既有 tool 槽位 → push 到末尾，得到
/// `[user, assistant(tc), tool(result)]` ——严格 provider 接受的标准序列
/// （tool 消息紧跟其 assistant tool_calls 消息）。续行 LLM 以自己的口吻
/// 向用户呈现远程执行结果，还可继续多步工具链。
pub(crate) fn build_dispatch_snapshot_messages(
    task_text: &str,
    target_node: &str,
    tool_call_id: &str,
) -> Vec<LlmMessage> {
    let args = serde_json::json!({
        "target": target_node,
        "message": task_text,
    })
    .to_string();
    vec![
        LlmMessage {
            role: "user".to_string(),
            content: task_text.to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        },
        LlmMessage {
            role: "assistant".to_string(),
            content: String::new(),
            tool_calls: Some(vec![ToolCallInfo {
                id: tool_call_id.to_string(),
                name: "cluster_rpc".to_string(),
                arguments: args,
            }]),
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        },
    ]
}

impl AgentLoop {
    /// Dispatch a maintenance command to its implementation (shared by the
    /// serial tail and the spawned pump task).
    ///
    /// `channel`/`chat_id` = 发起方回执路由（Compact 臂的进行中徽标帧经
    /// [`AgentLoop::compact_session_noticed`] 发给发起连接；Clear/Undo 不用）。
    pub(crate) async fn handle_maintenance(
        &self,
        kind: SessionMaintenance,
        session_key: &str,
        channel: &str,
        chat_id: &str,
    ) -> String {
        match kind {
            SessionMaintenance::Compact => {
                match self
                    .compact_session_noticed(session_key, channel, chat_id)
                    .await
                {
                    Ok(receipt) => receipt,
                    Err(e) => format!("⚠ 压缩未完成：{e}"),
                }
            }
            SessionMaintenance::Clear => match self.clear_session(session_key).await {
                Ok(receipt) => receipt,
                Err(e) => format!("⚠ 清空未完成：{e}"),
            },
            SessionMaintenance::Undo => match self.rewind_last_turn(session_key).await {
                Ok(v) => {
                    // 真实消息行数（removed_messages）优先——raw
                    // removed_count 在「回退→重问→再回退」常见流里混着旧
                    // 注记行会灌水；老后端无此字段时回落 raw（wire 兼容）。
                    let removed = v["removed_messages"]
                        .as_u64()
                        .or_else(|| v["removed_count"].as_u64())
                        .unwrap_or(0);
                    let mut s = format!("✓ 已撤销上一轮：移除 {removed} 条消息");
                    match v["file_restore"].as_str() {
                        Some("applied") => {
                            let written = v["restored_files"]["written"]
                                .as_array()
                                .map_or(0, |a| a.len());
                            let deleted = v["restored_files"]["deleted"]
                                .as_array()
                                .map_or(0, |a| a.len());
                            s.push_str(&format!(
                                "；文件已还原（恢复 {written} 个、删除 {deleted} 个）"
                            ));
                        }
                        _ => {
                            if let Some(note) =
                                v["file_restore_note"].as_str().filter(|n| !n.is_empty())
                            {
                                s.push_str(&format!("；{note}"));
                            }
                        }
                    }
                    s.push('。');
                    s
                }
                Err(e) => format!("⚠ 撤销未完成：{e}"),
            },
        }
    }

    // -----------------------------------------------------------------------
    // (devtool-upgrade): 用户直发远程编码任务派发
    // -----------------------------------------------------------------------

    /// 处理 `/build <task> repo:<node>` 用户直派发（serial tail 与 spawned
    /// pump task 共用）。会话已在 gate 获取；本 fn 结束前负责释放。
    ///
    /// 流程：
    /// ① ⏳ 收据先发（ACK 等待可达分钟级，不晾用户）；
    /// ② 会话一致性——user 行落 chat_log + session store（原命令原文），
    ///    续行端只追加 assistant 行，两半对称；
    /// ③ 合成 `cluster_rpc` 工具调用走 `handle_tool_call` 全管线——estop /
    ///    hidden / Plan 闸 / 安全 8 层 / guardian 全部生效（9 层安全零降级，
    ///    这是直接调工具对象被否决的原因）；
    /// ④ `__ASYNC__` ACK → 存自足续行快照（`build_dispatch_snapshot_messages`
    ///    合成最小合法序列），完成回调复用 `run_continuation_turn`
    ///    （续行回主路：快照恢复 / 持久化 / 回原通道 / 崩溃恢复，执行面
    ///    走主循环 run_llm_loop 全管线）；
    /// ⑤ 同步结果或 Err（集群未启用 / 节点不存在 / 自调用守卫）→ 直接回复。
    pub(crate) async fn process_user_dispatch(
        &self,
        msg: &nemesis_types::channel::InboundMessage,
        task_text: &str,
        node_id: &str,
        session_key: &str,
    ) {
        // panic 兜底守卫（同 admitted/维护尾巴
        // ——RPC ACK 等待/落盘路径 panic 展开时释放会话）。正常路径在两个
        // 出口各显式 drop（= 原 release_session），均先于 drain。
        let _busy_guard = super::admission::SessionBusyGuard::new(self, session_key);
        // ① 收据先发（系统回执 receipt=true——结果回灌才是终局）。
        // 瞬态帧不落盘（user 行在②落）→ Some(false) 不占行号锚。
        let receipt = format!("⏳ 已把编码任务派发给节点 {node_id}，完成后自动回复结果。");
        self.finish_message(msg, receipt, None, false, true, Some(false), None)
            .await;

        // ② 会话一致性：user 行落盘（原命令原文——派发上下文可追溯）。
        // SB：同正常轮——首行落盘 = 会话物化 → 发布事件。
        let log_existed = Self::session_log_exists_before_append(session_key);
        crate::chat_log::append_chat_log_meta(
            session_key,
            "user",
            &msg.content,
            &crate::chat_log::ChatLogMeta {
                model: None,
                cron_job_id: None,
                cron_job_name: None,
                images: &[],
                file_changes: &[],
                deliverables: &[],
                checkpoint_turn: None,
                steer: false,
                work: None,

                source_node: None,
                system_notice: None, // 用户派发的编码任务原文，正常用户气泡
                // 批 C ⑥：真人来源通道标记（同 admission 真人 user 行）。
                channel: Some(&msg.channel),
            },
        );
        if !log_existed {
            self.emit_session_created(session_key);
        }
        if let Some(ref store) = self.session_store {
            store.add_message(session_key, "user", &msg.content);
        }

        // ③ 合成工具调用 → 全管线提交。
        let tc_id = format!("ud-{}", uuid::Uuid::new_v4().simple());
        let tool_call = ToolCallInfo {
            id: tc_id.clone(),
            name: "cluster_rpc".to_string(),
            arguments: serde_json::json!({
                "target": node_id,
                "message": task_text,
            })
            .to_string(),
        };
        let context = RequestContext::new(&msg.channel, &msg.chat_id, &msg.sender_id, session_key);
        let result = self.handle_tool_call(&tool_call, &context).await;

        // ④ ACK → 存自足续行快照。
        if let Some(rest) = result.strip_prefix("__ASYNC__:") {
            let parts: Vec<&str> = rest.splitn(4, ':').collect();
            if parts.len() >= 2 {
                let task_id = parts[0];
                let target_id = parts[1];
                if let Some(ref mgr) = self.continuation_manager {
                    let messages = build_dispatch_snapshot_messages(task_text, node_id, &tc_id);
                    // 对端 ID 随快照落盘——A 侧重启后恢复轮询知道问谁。
                    mgr.save_continuation_with_images(
                        task_id,
                        messages,
                        &tc_id,
                        &msg.channel,
                        &msg.chat_id,
                        session_key,
                        target_id,
                        &[],
                    )
                    .await;
                    info!(
                        "[AgentLoop] User dispatch accepted: task_id={}, target={}, session={}",
                        task_id, target_id, session_key
                    );
                } else {
                    // 无续行管理器（测试/独立模式）：结果无法回灌，诚实告知。
                    // 本路径零落盘（直派终局只在续行回灌路径落盘）→
                    // Some(false) 不占行号锚。
                    warn!(
                        "[AgentLoop] User dispatch ACK but no continuation manager; result cannot be delivered"
                    );
                    self.finish_message(
                        msg,
                        "⚠ 任务已提交但本实例不支持续行回灌（无 continuation manager），结果无法自动回复。".to_string(),
                        None,
                        true,
                        false,
                        Some(false),
                        None,
                    )
                    .await;
                }
                drop(_busy_guard); // = release_session（ACK 出口；panic 展开由守卫兜底）
                // ACK 出口同样排空排队消息（与 admitted/维护尾巴同源，
                // 真模型验证发现的滞留修复）。
                self.drain_next_turn_queue(session_key).await;
                return;
            }
            // 格式异常（段数不足）→ 落到下方按普通文本回复。
        }

        // ⑤ 同步结果或错误：直接回复（handle_tool_call 把错误编码在返回串）。
        // 本路径零落盘（同步结果不走续行回灌的落盘链）→ Some(false)
        // 不占行号锚。
        self.finish_message(msg, result, None, true, false, Some(false), None)
            .await;
        drop(_busy_guard); // = release_session（同步出口；panic 展开由守卫兜底）
        // 排队消息排空（与 admitted/维护尾巴同源，滞留修复）。
        self.drain_next_turn_queue(session_key).await;
    }

    /// 手动清空会话入口。chat_log 截断（jsonl-first，令 rebuild 路径
    /// 无旧内容可复活——sessions.clear 同纪律）+ SessionStore 清除（内存
    /// 条目 + 磁盘 json，下一回合 get_or_create 重建空会话）。key 保留，
    /// 会话继续可用。实例按回合从 store 重建，无驻留内存态需要清。
    pub async fn clear_session(&self, session_key: &str) -> Result<String, String> {
        // jsonl 清空失败诚实报错（旧形态 warn-only 后
        // 照样回「✓ 已清空」，jsonl 残留 + store 先清 = self-heal 复活）。
        // BUG-20261208-052：clear_chat_log 全量 jsonl 读 + 截断写，
        // run_off_worker 移出 tokio worker（sessions.clear 同源纪律）。
        nemesis_utils::blocking::run_off_worker(|| crate::chat_log::clear_chat_log(session_key))?;
        if let Some(ref store) = self.session_store {
            store.clear_session(session_key);
        }
        // （实报锚定）清空后历史为空，provider 锚点描述的整请求已不存在
        // → 作废回落纯估算（invalidate_provider_anchor 单点语义）。
        self.invalidate_provider_anchor(session_key);
        info!("[AgentLoop] Manual clear for {}", session_key);
        Ok("✓ 已清空会话历史".to_string())
    }
}
