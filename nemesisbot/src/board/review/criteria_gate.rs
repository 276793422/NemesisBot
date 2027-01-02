//! 标准确认触点（标准有效性闸批 3）——「人对标准的最终裁决权」闸。
//!
//! 两个挂点、四条续跑臂：
//! - **评审闸** [`run_criteria_gate`]（PRD 流程挂点，board_review 主评审
//!   链装配）：product 职能单的收货/转人工结论在落地前，对定稿 PRD 正文
//!   重跑宿主可行性扫描——**用户原话显式缺口**（情况 1：用户点名要的、
//!   本机做不到的判据，批 2 prd_gate 刻意不拦、只拦 AI 臆造）或机器对账
//!   违规兜底命中，或**评审申报的越权扩展**（情况 2：product-accuracy
//!   分镜 `scope_expansions`，BUG-20261217-012 接线）→ 挂「标准确认」
//!   人工卡（web touchpoints），评审周期被消费（Ok(true)），单据停
//!   in_review 等人。无缺口且无扩展 / 开关放行 / PRD 读不到 = 让位
//!   （Ok(false)，常规臂继续）。
//! - **续跑路由** [`run_criteria_resume`]：标准确认卡收口动作（confirm /
//!   timeout_default / cut_expansions / veto_local）按载荷 origin 分臂：
//!   - `prd_review`：确认/超时默认（proceed_with_gaps）= estop 检查点 →
//!     复用 AutoAccept 收货链（auto_accept_and_settle + 决策审计 + 本地
//!     工作集落定 + 接力闭合）；否决 = 证据回灌重派（镜像原型触点
//!     veto 臂：尾派发执行者 + `[标准确认返工]` 前缀 gap）。
//!   - `plan_confirm`（无 PRD 流程，`board_plan_effect` 持有计划）：确认 =
//!     按持有计划发车；砍扩展/否决 = 方向修订注入 + 按用户原话范围重拆。
//!
//! 卡挂起的幂等/让位语义：已有 pending 标准确认卡 = 本轮周期被消费
//! （Ok(true)，不重复挂卡）；最新卡已 Confirmed = 人已裁决过（Ok(false)
//! 让 AutoAccept 落地——estop 停车 + release 复评恢复链不二问同一裁决：
//! 确认时急停挂起 → 停车入队，release 后复评扫描重跑评审，闸让位收货）。

use std::sync::Arc;

use tracing::{debug, info, warn};

use super::{BoardReviewDeps, DispatchErrTriage, triage_dispatch_err};

// ---------------------------------------------------------------------------
// 评审闸（PRD 流程挂点）
// ---------------------------------------------------------------------------

/// PRD 评审收货前的标准确认闸。返回 Ok(true) = 本轮评审周期已被消费
/// （卡已挂 / 在途卡等待）；Ok(false) = 让位（无缺口/无扩展申报/开关放行/
/// 读不到 PRD/人已确认过）。`intercepted_auto_accept` = 语义评审原始结论
/// （auto_accept=true / suggest_manual=false），进卡载荷供人看语境。
/// `scope_expansions` = 评审 product-accuracy 分镜申报的越权扩展清单
/// （BUG-20261217-012 接线：此前解析后全链零消费——批 3 情况 2「AI 超出
/// 用户原话做了重型功能扩展」的 PRD 挂点缺失，评审申报被静默丢弃）。
/// 全链同步（store/落盘/挂卡均同步面），评审宿主是 async fn 但零 await。
pub(crate) fn run_criteria_gate(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    project_dir: Option<&std::path::Path>,
    intercepted_auto_accept: bool,
    scope_expansions: &[nemesis_board::planner::ScopeExpansion],
) -> Result<bool, String> {
    // 身份守卫（seam 已判，此处纵深防御）。
    if !super::prd_gate::is_prd_issue(issue.required_profession.as_deref()) {
        return Ok(false);
    }
    let env = crate::board::host_env::host_env_facts(Some(&deps.home));
    if env.allow_out_of_env_criteria {
        return Ok(false);
    }
    let Some(prd_text) = super::prd_gate::read_final_prd(&deps.workspace, project_dir) else {
        return Ok(false);
    };
    // 在途卡 = 消费（等人工，不重复挂）；最新卡已确认 = 人已裁决，让位。
    match deps.store.list_touchpoints_by_issue(issue.id) {
        Ok(tps) => {
            if tps.iter().any(|t| {
                t.kind == nemesis_board::TouchpointKind::Criteria
                    && t.status == nemesis_board::TouchpointStatus::Pending
            }) {
                debug!(
                    "[BoardReview] issue {} 标准确认卡在途，评审让位等人工",
                    issue.id
                );
                return Ok(true);
            }
            if let Some(latest) = tps
                .iter()
                .filter(|t| t.kind == nemesis_board::TouchpointKind::Criteria)
                .max_by_key(|t| t.id)
                && latest.status == nemesis_board::TouchpointStatus::Confirmed
            {
                debug!(
                    "[BoardReview] issue {} 标准确认卡已确认（tp {}），闸让位收货",
                    issue.id, latest.id
                );
                return Ok(false);
            }
        }
        Err(e) => warn!(
            "[BoardReview] issue {} 标准确认卡在途检查失败（{}）——按无卡继续",
            issue.id, e
        ),
    }
    let user_origin = super::prd_gate::user_origin_text(&deps.store, issue);
    let scan = nemesis_board::host_env_feasibility_scan(
        &[prd_text.as_str()],
        &env,
        user_origin.as_deref(),
    );
    // 情况 1 = 用户原话显式缺口（确认对象）；violations 臂 = 机器对账兜底
    // （批 2 prd_gate 已把 AI 臆造违规在交付评审现场打回，正常流到不了
    // 这里；真流到 = 人看得见比静默收货诚实）；情况 2 = 评审申报的越权
    // 扩展（BUG-20261217-012 接线，批 3「挂卡问要不要保留」）。
    let mut gaps: Vec<String> = scan.user_explicit_gaps.clone();
    for v in &scan.violations {
        gaps.push(format!("（机器对账）[{}] {}", v.pattern_id, v.evidence));
    }
    if gaps.is_empty() && scope_expansions.is_empty() {
        return Ok(false);
    }
    let expansions_json: Vec<serde_json::Value> = scope_expansions
        .iter()
        .map(|e| serde_json::json!({ "feature": e.feature, "reason": e.reason }))
        .collect();
    let payload = serde_json::json!({
        "origin": "prd_review",
        "gaps": gaps,
        // 情况 2 数据源（超时默认投影按本键分流：有扩展 = cut_expansions，
        // touchpoint.rs criteria_default_action_from_payload 同源）。
        "expansions": expansions_json,
        "intercepted": if intercepted_auto_accept {
            "auto_accept"
        } else {
            "suggest_manual"
        },
    })
    .to_string();
    let cfg = nemesis_web::handlers::board::touchpoints::live_attendance_config();
    let tp = nemesis_web::handlers::board::touchpoints::create_criteria_card(
        &deps.store,
        &cfg,
        &nemesis_board::Actor::system("board"),
        issue.id,
        issue.project_id,
        &payload,
    )
    .map_err(|e| {
        // fail-closed：卡挂不起来 = 确认窗口不存在，评审结论不能静默落地。
        format!("标准确认卡挂起失败：{e}")
    })?;
    let reasons = gaps
        .iter()
        .map(|g| format!("- {g}"))
        .collect::<Vec<_>>()
        .join("\n");
    // 情况 2 渲染段（人看得见在确认什么扩展）；无扩展 = 空串不添空节。
    let expansions_render = if scope_expansions.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n**评审申报的越权扩展（超出用户原话范围，请裁决是否保留）**：\n{}",
            scope_expansions
                .iter()
                .map(|e| format!("- {}（{}）", e.feature, e.reason))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    let _ = deps.store.add_comment(nemesis_board::NewComment {
        issue_id: issue.id,
        author: nemesis_board::Actor::system("board"),
        content: format!(
            "📐 评审结论暂缓落地：PRD 需要你确认——\n{reasons}{expansions_render}\n\n请到工作台处理「标准确认」卡：确认 = 现状收货（缺口已留档照干）；砍扩展 = 按用户原话范围返工；否决 = 按你的意见重派返工；超时默认 = {}。",
            if scope_expansions.is_empty() {
                "接受缺口继续"
            } else {
                "砍掉扩展按原话范围返工"
            }
        ),
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    });
    info!(
        "[BoardReview] issue {} 标准确认卡已挂（touchpoint {}，{} 条缺口，{} 条扩展申报；原结论 {}）",
        issue.id,
        tp.id,
        gaps.len(),
        scope_expansions.len(),
        if intercepted_auto_accept {
            "auto_accept"
        } else {
            "suggest_manual"
        }
    );
    Ok(true)
}

// ---------------------------------------------------------------------------
// 续跑路由（web touchpoints 收口漏斗经 S4 槽回调）
// ---------------------------------------------------------------------------

/// 标准确认卡续跑单一入口。`action` 词表 = web 收口漏斗的 fire_resume
/// 动作：confirm / timeout_default / cut_expansions / veto_local。
/// timeout_default 按卡载荷派生默认动作（挂卡时投影同源：有扩展 =
/// cut_expansions，否则 proceed_with_gaps）。全链同步（fire_resume 是
/// sync 闭包契约，宿主在 tokio worker 线程上——禁 block_on）。
pub(crate) fn run_criteria_resume(
    deps: &BoardReviewDeps,
    agent_loop: Option<Arc<nemesis_agent::r#loop::AgentLoop>>,
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    hub: Option<Arc<nemesis_web::events::EventHub>>,
    home: Option<std::path::PathBuf>,
    issue_id: i64,
    touchpoint_id: i64,
    action: &str,
    human_input: &str,
) -> Result<(), String> {
    let store = &deps.store;
    let tp = store
        .get_touchpoint(touchpoint_id)?
        .ok_or_else(|| format!("标准确认触点 {touchpoint_id} 不存在"))?;
    if tp.kind != nemesis_board::TouchpointKind::Criteria {
        return Err(format!(
            "触点 {touchpoint_id} 不是标准确认卡（kind={}）",
            tp.kind
        ));
    }
    let parsed_payload: serde_json::Value = serde_json::from_str(if tp.payload.trim().is_empty() {
        "{}"
    } else {
        &tp.payload
    })
    .unwrap_or(serde_json::Value::Null);
    let effective = if action == "timeout_default" {
        nemesis_board::default_action_for_payload(tp.kind, &tp.payload)
    } else {
        action
    };
    let origin = parsed_payload
        .get("origin")
        .and_then(|o| o.as_str())
        .unwrap_or("prd_review");
    let reason = serde_json::from_str::<serde_json::Value>(if human_input.trim().is_empty() {
        "{}"
    } else {
        human_input
    })
    .ok()
    .and_then(|v| {
        v.get("reason")
            .and_then(|r| r.as_str())
            .map(|s| s.trim().to_string())
    })
    .unwrap_or_default();
    // plan_confirm（无 PRD 流程）：持有计划三臂全在 board_plan_effect。
    if origin == "plan_confirm" {
        // 急停守卫：续跑是看板自动动作，急停挂起 = 不发车/不重拆（卡已
        // 终态，释放后走 review.retrigger 或手动重拆恢复；持有计划在
        // 进程内存中仍活着，同进程 release 后人工可再裁决入口引导评论）。
        if deps.estop.is_engaged() {
            let _ = store.add_comment(nemesis_board::NewComment {
                issue_id,
                author: nemesis_board::Actor::system("board"),
                content: "⛔ estop 急停中：标准确认续跑暂缓（急停释放后请重试确认或手动重拆）"
                    .to_string(),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            });
            return Err("急停挂起：标准确认续跑暂缓".to_string());
        }
        return crate::board::plan_effect::criteria_plan_resume(
            store,
            agent_loop,
            cluster,
            hub,
            home.as_deref(),
            issue_id,
            effective,
            &reason,
        );
    }
    // prd_review（缺 origin 视为 prd——旧载荷兜底）。
    match effective {
        "confirm" | "proceed_with_gaps" => {
            // estop 检查点（EST-03 同款）：确认落 done 是自动流转动作，
            // 急停挂起 = 停车入队（release 复评恢复；触点已 Confirmed
            // 终态，复评时闸按「最新卡已确认」让位，不二问同一裁决）。
            if super::estop_fuse_engaged(deps, issue_id, super::ParkedKind::Issue) {
                return Err("急停挂起：已停车入队，release 后复评恢复".to_string());
            }
            let issue = store.get_issue(issue_id)?;
            let gaps = payload_gaps(&parsed_payload);
            super::parent_project::auto_accept_and_settle(deps, issue_id, &gaps)?;
            super::record_auto_decide(
                deps,
                issue_id,
                "auto_accept",
                "criteria_confirm",
                serde_json::json!({
                    "origin": "criteria_confirm",
                    "touchpoint_id": touchpoint_id,
                    "reasons": gaps,
                }),
            );
            let dispatches = store.list_dispatches(issue_id).unwrap_or_default();
            super::settle_local_delivery_worktree(
                deps,
                &issue,
                dispatches.last().map(|d| d.task_id.as_str()),
            );
            super::close_relay_round_if_due(store, issue_id, &dispatches);
            info!(
                "[BoardReview] issue {issue_id} 标准确认收货（缺口 {} 条已留档照干）",
                gaps.len()
            );
            Ok(())
        }
        "veto_local" => {
            let gap = if reason.is_empty() {
                "标准确认返工（人工否决，未给原因）".to_string()
            } else {
                format!("[标准确认返工] {reason}")
            };
            let dispatches = store.list_dispatches(issue_id).unwrap_or_default();
            // 尾派发执行者（无派发记录/执行者名空 = self 本地）。
            let target = dispatches
                .last()
                .map(|d| d.worker_id.clone())
                .filter(|w| !w.trim().is_empty())
                .unwrap_or_else(|| "self".to_string());
            let reviewer = nemesis_board::Actor::agent(deps.identity.node_id());
            // 否决差距先落盘再派发（BUG-20270102-009，对齐 agent FAIL 臂
            // 「评论先于重派」的持久化纪律）：重派任何失败形态（R-9 触路径
            // 互斥 / estop / 竞态让位 / 送达失败）后 sweep 延后重试经
            // recover_review_feedback 回灌差距——纯内存传递在失败路径丢失
            // = 延后重派变掷骰子。
            store
                .add_comment(nemesis_board::NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: format!("❌ 标准确认否决：{gap}"),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::Comment,
                })
                .map_err(|e| format!("标准确认否决差距落盘失败：{e}"))?;
            let backend = nemesis_web::handlers::board::resolve_remote_backend(
                &target,
                Some(&deps.cluster),
                store,
            );
            match nemesis_workflow_core::dispatch::dispatch_issue_core(
                store,
                backend,
                issue_id,
                &target,
                &reviewer,
                Some(&gap),
            ) {
                Ok(_) => {
                    info!("[BoardReview] issue {issue_id} 标准确认否决 → 证据回灌重派 → {target}");
                    Ok(())
                }
                Err(e) => {
                    // Err 三分诊（BUG-20270102-009，对齐同批 R-9 消费纪律：
                    // R-9 触路径互斥是瞬时态——拒绝臂已在 dispatch_issue_core
                    // 内武装延后池，此处静默让位即可，写「请人工处理」是对
                    // 现场撒谎；estop 如实上报；真失败才落 ⛔ 转人工）。
                    match triage_dispatch_err(deps, issue_id, "标准确认否决重派", &e) {
                        DispatchErrTriage::RaceYield => Ok(()),
                        DispatchErrTriage::EstopFrozen => {
                            Err(format!("标准确认否决重派受阻（estop 生效）：{e}"))
                        }
                        DispatchErrTriage::RealFailure => {
                            let err_short: String = e.chars().take(200).collect();
                            let _ = store.add_comment(nemesis_board::NewComment {
                                issue_id,
                                author: nemesis_board::Actor::system("board"),
                                content: format!(
                                    "⛔ 标准确认否决重派失败（{target}）：{err_short}；请人工处理派发"
                                ),
                                parent_id: None,
                                ctype: nemesis_board::CommentType::System,
                            });
                            warn!("[BoardReview] issue {issue_id} 标准确认否决重派失败：{e}");
                            Err(format!("标准确认否决重派失败：{e}"))
                        }
                    }
                }
            }
        }
        "cut_expansions" => {
            // 砍扩展（BUG-20261217-012 接线 prd_review 语义）：按用户原话
            // 范围返工——重派交付方修订（gap 携带扩展明细，与 veto_local
            // 同构；批 3 设计「用户删改意见 → 自动回灌 PRD 定稿单修订后
            // 重过批 2 对账」）。此前本臂 Err 拒绝 prd_review 卡 = 死角
            // （写入端不写 expansions 键时超时投影恒 proceed_with_gaps，
            // 接线后 cut_expansions 可经人工动作或超时默认投影到达）。
            let expansions: Vec<String> = parsed_payload
                .get("expansions")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|e| {
                            let f = e.get("feature").and_then(|v| v.as_str()).unwrap_or("");
                            (!f.trim().is_empty()).then(|| f.to_string())
                        })
                        .collect()
                })
                .unwrap_or_default();
            let expansion_note = if expansions.is_empty() {
                String::new()
            } else {
                format!("须删除的越权扩展：{}", expansions.join("、"))
            };
            let gap = format!(
                "[标准确认·砍扩展返工] {}{}按用户原话范围修订后重新交付（重过宿主可行性对账）",
                reason,
                if expansion_note.is_empty() {
                    String::new()
                } else {
                    format!("{expansion_note}；")
                }
            );
            let dispatches = store.list_dispatches(issue_id).unwrap_or_default();
            let target = dispatches
                .last()
                .map(|d| d.worker_id.clone())
                .filter(|w| !w.trim().is_empty())
                .unwrap_or_else(|| "self".to_string());
            let reviewer = nemesis_board::Actor::agent(deps.identity.node_id());
            // 砍扩展差距先落盘再派发（BUG-20270102-009，与 veto_local 同构
            // ——失败路径 sweep 延后重试经 recover_review_feedback 回灌）。
            store
                .add_comment(nemesis_board::NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: format!("❌ 标准确认砍扩展：{gap}"),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::Comment,
                })
                .map_err(|e| format!("标准确认砍扩展差距落盘失败：{e}"))?;
            let backend = nemesis_web::handlers::board::resolve_remote_backend(
                &target,
                Some(&deps.cluster),
                store,
            );
            match nemesis_workflow_core::dispatch::dispatch_issue_core(
                store,
                backend,
                issue_id,
                &target,
                &reviewer,
                Some(&gap),
            ) {
                Ok(_) => {
                    info!(
                        "[BoardReview] issue {issue_id} 标准确认砍扩展 → 按原话范围返工重派 → {target}"
                    );
                    Ok(())
                }
                Err(e) => {
                    // Err 三分诊（BUG-20270102-009，与 veto_local 同构）。
                    match triage_dispatch_err(deps, issue_id, "标准确认砍扩展重派", &e) {
                        DispatchErrTriage::RaceYield => Ok(()),
                        DispatchErrTriage::EstopFrozen => {
                            Err(format!("标准确认砍扩展重派受阻（estop 生效）：{e}"))
                        }
                        DispatchErrTriage::RealFailure => {
                            let err_short: String = e.chars().take(200).collect();
                            let _ = store.add_comment(nemesis_board::NewComment {
                                issue_id,
                                author: nemesis_board::Actor::system("board"),
                                content: format!(
                                    "⛔ 标准确认砍扩展重派失败（{target}）：{err_short}；请人工处理派发"
                                ),
                                parent_id: None,
                                ctype: nemesis_board::CommentType::System,
                            });
                            warn!("[BoardReview] issue {issue_id} 标准确认砍扩展重派失败：{e}");
                            Err(format!("标准确认砍扩展重派失败：{e}"))
                        }
                    }
                }
            }
        }
        other => Err(format!(
            "未知标准确认续跑动作 \"{other}\"（可选：confirm / timeout_default / cut_expansions / veto_local）"
        )),
    }
}

/// 卡载荷 gaps 提取（prd_review 形态：`{"gaps": [..]}` 字符串数组）。
fn payload_gaps(payload: &serde_json::Value) -> Vec<String> {
    payload
        .get("gaps")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|g| g.as_str())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
