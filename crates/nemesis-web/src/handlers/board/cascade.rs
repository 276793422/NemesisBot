// 机械拆分：本文件内容由 board.rs 原样搬入（纯代码搬家，行为零变更）。

use super::*;

/// 父单状态联动：业务实子树（Subtree 闭包，SAN-06/08；**批 2 辅助单
/// 排除**——修订单/涟漪单/补救单/返工单不进判定，纯辅助子树零动作）全部
/// done → 父单 in_review；实子树任一 cancelled → 父单 in_review + 系统
/// 评论标注缺口（人工裁决重开或取消）。backlog/todo 先推 in_progress
/// （状态机不允许跨列）。
/// 沿祖先链向上传播**（visited 防环）：终态父单不再早退阻断——状态机
/// 拒绝终态转移（不强行推列）但缺口评论照写、上层继续重估。旧实现只动
/// 直接父单且终态早退，中间层 done 之后其下取消叶子对上层永久冻结（收口
/// 汇报声称完成而子树实际存在取消缺口）。
/// B1.5 零 cfg 纪律解除 cfg 门：store-only 体（回灌接缝 apply_review_decision
/// 的 Accept 臂与 on_issue_settled 双侧消费），核心编排层不随 cluster 裁剪。
pub fn sync_parent_status(
    store: &Arc<BoardStore>,
    parent_id: i64,
    actor: &Actor,
) -> Result<(), String> {
    let mut visited: std::collections::HashSet<i64> = std::collections::HashSet::new();
    let mut cur = Some(parent_id);
    while let Some(pid) = cur {
        if !visited.insert(pid) {
            break; // 数据异常 parent 自引用——防御性截断
        }
        cur = sync_one_parent(store, pid, actor)?;
    }
    Ok(())
}

/// 单层联动（[`sync_parent_status`] 内部）：评估 parent 的整棵子树并推
/// 进状态 → 返回再上一层父单 id（None = 已到顶）。
/// B1.5 零 cfg 纪律随 sync_parent_status 同步解除（同体）。
fn sync_one_parent(
    store: &Arc<BoardStore>,
    parent_id: i64,
    actor: &Actor,
) -> Result<Option<i64>, String> {
    let parent = store.get_issue(parent_id)?;
    let next = parent.parent_issue_id;
    let terminal = parent.status.is_terminal();
    // 子树闭包（SAN-08 Subtree）：只走父子边，穿过中间层看全部后代。
    let subtree = store.descendants(&[parent_id], DescendantEdges::Subtree);
    // 辅助单排除（处置链重设计批 2——击杀链第⑥步）：修订单/涟漪对账单/
    // 补救子单/返工单是挂在执行单下方的临时工序，其终态（应用成功收场或
    // 失败取消）不代表业务进度。父单联动的终态判定（all_done /
    // any_cancelled / 缺口快照 / 终局钩子触发）只看业务实单——混入会把
    // 「挑战链正常收尾（修订单取消）」的父单误判 any_cancelled → 如实
    // 终局 → 级联抹掉整树（`1 healed ([7])` 根因）。纯辅助子树（如源单
    // 只挂修订单）= 无业务子树，联动判定不适用（零动作早退：挑战链收尾
    // 由修订评审漏斗管，不归父单联动）。FINISH 谓词保留全子树（在途
    // 派发闸不因过滤放宽：辅助单在飞时父单不垫升，与评审入口同口径）。
    let real_subtree: Vec<nemesis_board::models::Issue> = subtree
        .iter()
        .filter(|c| !is_auxiliary_issue(c))
        .cloned()
        .collect();
    if real_subtree.is_empty() {
        return Ok(next);
    }
    let all_done = real_subtree.iter().all(|c| c.status == IssueStatus::Done);
    let any_cancelled = real_subtree
        .iter()
        .any(|c| c.status == IssueStatus::Cancelled);
    if !all_done && !any_cancelled {
        return Ok(next);
    }

    // FINISH 谓词：全 done 垫升前过收口谓词（只 gate
    // all_done 分支——any_cancelled 分支维持原样：缺口评论+进评审等人工，
    // 语义不变）。谓词在正常路径恒真；全 done 却不满足 = 活跃派发在途或
    // 未裁决 unknown（c ③ 落盘的 `unknown:` 清单）——阻塞垫升/收口 +
    // 缺口评论显式列出（C- 去重），防「评审还没裁决完单子就被钩子拉走」。
    if all_done && !terminal {
        let unsatisfied = nemesis_board::finish::evaluate_parent_finish(store, &subtree);
        if !unsatisfied.is_empty() {
            tracing::warn!(
                "[Board] 父单 {parent_id} FINISH 收口闸未满足（{} 条），垫升/收口阻塞",
                unsatisfied.len()
            );
            if let Err(e) =
                nemesis_board::finish::write_finish_gap_comment(store, parent_id, &unsatisfied)
            {
                tracing::warn!("[Board] 父单 {parent_id} FINISH 缺口评论写入失败：{e}");
            }
            return Ok(next);
        }
    }

    // backlog/todo 不能直接进 in_review，先垫 in_progress（blocked 同理：
    // blocked→in_progress 合法而 blocked→in_review 非法—— 停车联动的
    // 受阻父单全子落定走这里必须先垫）。终态父单跳过一切推列。
    if !terminal
        && matches!(
            parent.status,
            IssueStatus::Backlog | IssueStatus::Todo | IssueStatus::Blocked
        )
    {
        store.transition_issue(parent_id, IssueStatus::InProgress, actor)?;
    }
    if all_done {
        if !terminal && parent.status != IssueStatus::InReview {
            store.transition_issue(parent_id, IssueStatus::InReview, actor)?;
        }
        // 全自动流转：子单全部落定 → 触发父单收口验收钩子。
        // 旗标判定在 hook 内（未注册 / auto_close_parent=false = no-op，
        // 等价现行为）；cancelled 缺口闸也在 hook 侧。终态父单已收过口，
        // 不重复触发。
        if !terminal && let Some(hook) = PARENT_REVIEW_HOOK.get() {
            hook(parent_id);
        }
    } else if !terminal && parent.status != IssueStatus::InReview {
        store.transition_issue(parent_id, IssueStatus::InReview, actor)?;
    }
    if !all_done {
        // any_cancelled 形态：父单进评审列停住等人工裁决（重开补交付或
        // 人工取消），不自动收口。缺口评论列全子树非 done 项。终态父单
        // （无法推列）也写：SAN-06 冻结缺口就此显形而非
        // 永久沉默。非终态父单也恒进入（缺口快照实时化）：旧防重语义
        // 「已在 in_review 不重复写」会把评论冻结在旧快照上（实况 NB-51
        // 评论列子单 in_review，实际已 cancelled）——防刷屏由下方逐字
        // 去重管（内容未变跳过，缺口集合变化补写显形）。
        let gap: Vec<String> = real_subtree
            .iter()
            .filter(|c| c.status != IssueStatus::Done)
            .map(|c| format!("{}（{}）", c.number, c.status))
            .collect();
        let content = format!(
            "⚠ 子任务存在未完成项，父任务收口进评审等待人工裁决：{}",
            gap.join("、")
        );
        // C-（复核）：缺口评论去重——与最近一条同款系统评论逐字比较，
        // 内容未变则跳过（终态父单每次子单落定触发 sync 都会重入本段，
        // 无去重即刷屏）；缺口集合变化时补写显形（SAN-06 语义不变）。
        let duplicated = store
            .list_comments(parent_id)
            .map(|cs| {
                cs.iter()
                    .rev()
                    .find(|cm| {
                        cm.ctype == nemesis_board::CommentType::System
                            && cm.content.starts_with("⚠ 子任务存在未完成项")
                    })
                    .is_some_and(|cm| cm.content == content)
            })
            .unwrap_or(false);
        if !duplicated {
            store.add_comment(nemesis_board::NewComment {
                issue_id: parent_id,
                author: nemesis_board::Actor::system("board"),
                content: content.clone(),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            })?;
            // 铃铛通知只对「含终局子单」的挂起形态响（缺口可感知性）：
            // 常规流转（纯在途子单）每单落定都会重写本评论，恒响会吵；
            // cancelled 在场的挂起形态才是需要人知情的异常形态（批 2：
            // 只看业务实单——辅助单取消是挑战链正常收尾，不响铃）。
            if real_subtree
                .iter()
                .any(|c| c.status == IssueStatus::Cancelled)
                && let Err(e) = store.notify_dispatch_event(
                    parent_id,
                    nemesis_board::notification_kind::REMEDIATION_ALERT,
                    &content,
                )
            {
                tracing::warn!("[Board] 父单 {parent_id} 缺口挂起站内通知失败：{e}");
            }
        }
    }
    Ok(next)
}

/// 父单联动对账 sweep（NB-55）：治愈「子树全终态、父单非终态且未进评审」
/// 的联动丢失形态。根因（BUG/2026-12-04_NB-55）：CLI 直写 store / agent 旁路
/// 收场不经 [`on_issue_settled`]（模块头已知边界），`sync_parent_status` 从未
/// 触发 → 父单静默卡 in_progress，顶层单顶住项目收口聚合检查。
///
/// 卡死签名 = 有子树 + 自己未推进列（backlog/todo/in_progress/blocked——
/// **in_review 刻意不在射程**：healed 后父单即 in_review，若纳入签名周期
/// sweep 会对「评审已升级停车等人工」的父单反复重发 PARENT_REVIEW_HOOK 刷评
/// 审；in_review 态归 replay/retrigger 管辖——子树含 cancelled 的 in_review
/// 父单是停车等人工裁决形态，同样不重触发）+ 业务实子树非空且全终态
/// （**批 2 辅助单排除**：修订单/涟漪单/补救单/返工单不进签名——纯辅助
/// 子树与「实单终态 + 辅助单在途」形态不命中，挑战挂起单（Blocked +
/// 活跃修订单）永不治愈）：
/// 正常流转中该形态不存在（终态落定必经 settle 联动同步父单），只出现在
/// 联动丢失场景。补跑 [`sync_parent_status`]（幂等内建：缺口评论逐字去重、
/// in_review 不重复推列、终态父单跳过、FINISH 谓词闸 all-done 臂）。
///
/// **调用序铁律**：必须在 `crate::board_review::replay_stuck_reviews` **之后**
/// ——本函数会把补出的 in_review 父单经 PARENT_REVIEW_HOOK 发评审，若先于
/// replay 跑，replay 会扫到「in_review 无结论（评审在飞）」二次发车。
///
/// 返回补联动过的父单 id 清单（sweep 日志 / 测试断言用）；单条失败只 warn
/// 不上抛（sweep 语义：尽力而为，下轮再补）。
pub fn reconcile_parent_status_all(store: &Arc<BoardStore>, actor: &Actor) -> Vec<i64> {
    let mut healed = Vec::new();
    let issues = match store.list_issues(&nemesis_board::IssueFilter::default()) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("[Board] 父单联动对账 sweep 读单据失败，跳过本轮：{e}");
            return healed;
        }
    };
    for issue in issues {
        // NB-55 本体就是顶层单（parent_issue_id = None）——候选判据是
        // 「有子树的未推进列单据」，叶子由下方 subtree 空判据自然排除，
        // 不看 parent_issue_id。
        if issue.status.is_terminal() {
            continue;
        }
        let subtree = store.descendants(&[issue.id], DescendantEdges::Subtree);
        // 辅助单排除（处置链重设计批 2——缺陷③）：卡死/治愈签名只看业务
        // 实单。纯辅助子树（如源单只挂修订单）与「实单终态 + 辅助单在途」
        // 形态都不再命中签名——修订单取消 ≠ 源单缺口裁决，挑战链收尾由
        // 修订评审漏斗管，对账器不得旁路（日志铁证 `1 healed ([7])` 的
        // 根因封死）。
        let real_subtree: Vec<_> = subtree.iter().filter(|c| !is_auxiliary_issue(c)).collect();
        if real_subtree.is_empty() || !real_subtree.iter().all(|c| c.status.is_terminal()) {
            continue;
        }
        // 挑战挂起保护（belt-and-suspenders）：Blocked + 活跃修订单在场的
        // 实单即使实子树全终态也永不「治愈」——挂起是挑战链的运行态，
        // 不是联动丢失（is_challenge_suspended 与 dispatch.rs 拒操闸同源）。
        if is_challenge_suspended(store, &issue) {
            continue;
        }
        // in_review 父单一律不在射程（防钩子重发刷评审）：评审已停车等
        // 人工的父单由人工 review.retrigger / 直接处置接管。
        if issue.status == IssueStatus::InReview {
            continue;
        }
        if let Err(e) = sync_parent_status(store, issue.id, actor) {
            tracing::warn!("[Board] 父单 {} 对账补联动失败：{e}", issue.id);
            continue;
        }
        healed.push(issue.id);
    }
    healed
}

/// 子单落定（done/cancelled）后的联动 = 补派触发器 + 父单收口：扫
/// dependents 中依赖已满足的待派子单补派（`dispatch_subissue_auto` 自带
/// 状态/在途/依赖闸），随后父单状态联动。错误只 warn 不上抛（联动是
/// 附加动作，不阻断落定本身）。接线点：WSAPI `issue.status` / `issue.move`
/// 落到 done/cancelled 时 + CLI `issue status` 终态转移（横扫补齐，
/// cluster=None 诚实降级）+ board_issue 工具 + replan 取消 + 人工
/// `issue.cancel`——级联落定的单一出口（2026-12-08 流程恢复后终局收口
/// 漏斗退役，取消侧统一走本函数）。
/// 返回级联阻塞的编号列表（`issue.cancel` 响应体披露；批 2 反转：
/// 级联阻塞取代级联取消——环节不可抹除）。
/// B1.5：下行动作拆出 [`settle_dispatch_downlink`]（落定接缝的簇下行实现，
/// 经 ISSUE_SETTLED_DISPATCH_HOOK 回调装配——本函数保留头部父单/项目联动
/// + 尾部转调）。
#[cfg(feature = "cluster")]
pub fn on_issue_settled(
    store: &Arc<BoardStore>,
    cluster: Option<&Arc<nemesis_cluster::cluster::Cluster>>,
    issue_id: i64,
    actor: &Actor,
) -> Vec<String> {
    // 环节封存臂（批 3 本地档接线）：done 落定即把执行根变更 commit 进
    // 项目目录仓库。置于联动最前——commit 顺序 = 验收顺序，先于父单
    // 垫升/补派波等后续动作（封存失败只 warn，不阻断下方联动）。
    seal_on_settle(store, issue_id);
    if let Ok(issue) = store.get_issue(issue_id)
        && let Some(pid) = issue.parent_issue_id
        && let Err(e) = sync_parent_status(store, pid, actor)
    {
        tracing::warn!("[Board] 父单 {pid} 联动失败：{e}");
    }
    // 顶层父单落定是项目收口验收的触发面（前置聚合检查在 notify 内，
    // 不过 = no-op）。
    notify_project_review_on_parent_done(store, issue_id);
    settle_dispatch_downlink(store, cluster, issue_id, actor)
}

/// 环节封存臂（专家自动阶梯与环节封存计划 批 3 本地档接线）：单子落定
/// done 后把执行根变更 commit 进项目目录仓库。内核唯一实现
/// `nemesis_workflow_core::seal::seal_delivery_commit_core`（统一铁律，
/// 用户拍板「流程尽量统一，千万不要做成两套」）——本函数只投影装配参数：
/// - exec_root = board 项目行 directory（v12 列绑定，create_project 写入）；
/// - summary = 最后一条评论类评论首实质行截 60（auto accept 先写验收
///   评论再落定，本臂执行时最后一条 Comment 即验收评论；无评论 =
///   「人工确认验收通过」）；
/// - worker = assignee_id（缺省 `self`）；顶层父单落 done = 里程碑臂
///   （summary=「父单收口里程碑」，无新改动时内核 `--allow-empty`）。
///
/// 静默跳过面（debug log，不是错误）：非 done / 伞单（容器单无工作
/// 语义）/ 无项目归属（主工作区散单——**绝不对主工作区 add -A**）/
/// 项目目录缺席。失败 = warn 不上抛（失败评论内核已落单）——封存是
/// 证据面增强，不是验收闸门，不反噬落定链。
#[cfg(feature = "cluster")]
fn seal_on_settle(store: &Arc<BoardStore>, issue_id: i64) {
    let Ok(issue) = store.get_issue(issue_id) else {
        return;
    };
    if issue.status != IssueStatus::Done || is_umbrella_issue(&issue) {
        return;
    }
    let root = match seal_exec_root_of(store, &issue) {
        Some(r) => r,
        None => {
            tracing::debug!(
                issue = %issue.number,
                "[Seal] 无项目归属或项目目录缺席，跳过环节封存（主工作区散单绝不 add -A）"
            );
            return;
        }
    };
    // 顶层父单收口 = 里程碑臂；子单 = 验收评论投影。
    let summary = if issue.parent_issue_id.is_none() {
        "父单收口里程碑".to_string()
    } else {
        store
            .list_comments(issue_id)
            .ok()
            .and_then(|cs| {
                cs.iter()
                    .rev()
                    .find(|c| c.ctype == CommentType::Comment)
                    .map(|c| summarize_verdict(&c.content))
            })
            .unwrap_or_else(|| "人工确认验收通过".to_string())
    };
    let worker = issue
        .assignee_id
        .clone()
        .unwrap_or_else(|| "self".to_string());
    let req = nemesis_workflow_core::seal::SealRequest {
        exec_root: &root,
        issue_number: &issue.number,
        issue_title: &issue.title,
        summary: &summary,
        worker: &worker,
    };
    match nemesis_workflow_core::seal::seal_delivery_commit_core(store, issue_id, &req) {
        Ok(Some(out)) => tracing::info!(
            issue = %issue.number,
            sha = %out.short_sha,
            empty = out.empty,
            files = out.files_changed,
            "[Seal] 本地档环节封存完成"
        ),
        Ok(None) => {} // 幂等跳过（reopen→done 重入不再打）
        Err(e) => tracing::warn!(
            "[Seal] 环节封存失败（失败评论已落单，修复原因后重试合法）：{}：{e}",
            issue.number
        ),
    }
}

/// 封存执行根裁决（本地档）：单的项目行 directory（存在且为目录才返回
/// Some）。封存臂与 audit.rollback revert 衔接共用的单一裁决点——无项目
/// 归属（主工作区散单）/ 目录缺席 = None（调用方静默跳过）。
fn seal_exec_root_of(
    store: &Arc<BoardStore>,
    issue: &nemesis_board::models::Issue,
) -> Option<std::path::PathBuf> {
    let dir = store.get_project(issue.project_id?).ok()?.directory?;
    let root = std::path::PathBuf::from(&dir);
    root.is_dir().then_some(root)
}

/// 验收评论摘要投影：跳过标记行（✅/❌ 开头）与空行，取首个实质行截
/// 60 字符（超出加省略号）；无实质行 = 「人工确认验收通过」。
#[cfg(feature = "cluster")]
fn summarize_verdict(content: &str) -> String {
    let line = content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('✅') && !l.starts_with('❌'));
    let mut s: String = line
        .unwrap_or("人工确认验收通过")
        .chars()
        .take(60)
        .collect();
    if line.is_some_and(|l| l.chars().count() > 60) {
        s.push('…');
    }
    s
}

/// audit.rollback 的封存回滚衔接（批 3）：决策回滚后把单上 📦 封存
/// commit 一并 revert（非 reset，历史保留——内核
/// `nemesis_workflow_core::seal::revert_delivery_commit_core` 唯一实现，
/// 与封存同一统一铁律）。静默跳过面：无项目归属 / 目录缺席 / 无 📦
/// 评论（环节未封存过）/ 里程碑 commit（无文件改动，无需 revert）。
/// 失败 = warn + 失败评论留痕（revert 撞后续环节改动需人工裁决，内核
/// 已 abort 保净工作树）。
pub fn seal_revert_on_rollback(store: &Arc<BoardStore>, issue: &nemesis_board::models::Issue) {
    let Some(root) = seal_exec_root_of(store, issue) else {
        return;
    };
    let Ok(comments) = store.list_comments(issue.id) else {
        return;
    };
    // 取「最后一条未被回滚的 📦」（BUG-20261217-030 同根修复）：回滚后
    // 重验收会叠加第二条封存评论——rollback 应 revert 最近有效环节，而非
    // 首条（首条可能已被回滚过，revert 它 = 反向的反向 = 恢复已回滚改动）。
    // 末条 📦 之后已有 ↩️ = 最近封存已被回滚，无可回滚物。
    let seal_c = comments
        .iter()
        .rev()
        .find(|c| c.content.contains("📦 已封存 commit"))
        .filter(|seal_c| {
            !comments
                .iter()
                .any(|c| c.id > seal_c.id && c.content.contains("↩️ 环节封存回滚"))
        });
    let Some(seal_c) = seal_c else {
        return; // 该环节未封存过 / 最近封存已被回滚 = 无可回滚物
    };
    if seal_c.content.contains("无文件改动") {
        tracing::debug!(
            issue = %issue.number,
            "[Seal] 封存 commit 无文件改动（里程碑或集群档环节标记），rollback 无需 revert"
        );
        return;
    }
    // sha 提取：评论形态「📦 已封存 commit <sha8>（注记）：NB-N 标题」
    // ——前缀后取 8 字符（恒 short_sha；「：」非空白，不能按词切分）。
    let sha: String = seal_c
        .content
        .split("📦 已封存 commit")
        .nth(1)
        .map(|rest| rest.trim_start().chars().take(8).collect())
        .unwrap_or_default();
    if sha.is_empty() {
        tracing::warn!(
            issue = %issue.number,
            "[Seal] 📦 评论缺 sha8，rollback 无法定位封存 commit"
        );
        return;
    }
    match nemesis_workflow_core::seal::revert_delivery_commit_core(
        store,
        issue.id,
        &root,
        &issue.number,
        &sha,
    ) {
        Ok(new_sha) => tracing::info!(
            issue = %issue.number,
            reverted = %sha,
            new = %new_sha,
            "[Seal] rollback 衔接 revert 完成（历史保留）"
        ),
        Err(e) => {
            tracing::warn!(
                "[Seal] rollback 衔接 revert 失败（需人工处理）：{}：{e}",
                issue.number
            );
            let reason: String = e.split_whitespace().collect::<Vec<_>>().join(" ");
            let _ = store.add_comment(nemesis_board::NewComment {
                issue_id: issue.id,
                author: Actor::system("board"),
                content: format!("↩️ 环节封存回滚失败：{reason}"),
                parent_id: None,
                ctype: CommentType::System,
            });
        }
    }
}

/// 落定下行动作（B1.5 回灌接缝的簇下行实现；cfg 纪律：签名携带 cluster
/// 类型——外围真实环境件随 cluster 门，与 cluster_backend.rs 分界一致；
/// 零 cfg 核心是 writeback.rs 的 apply_review_decision + 钩子槽，本函数
/// 是 bot 装配层经 ISSUE_SETTLED_DISPATCH_HOOK 回调注入的实现面）。
/// 取消 → 依赖闸死链级联阻塞；非取消 → 依赖满足的待派子单补派。
/// 返回级联阻塞的编号列表（`issue.cancel` 响应体披露）。
#[cfg(feature = "cluster")]
pub fn settle_dispatch_downlink(
    store: &Arc<BoardStore>,
    cluster: Option<&Arc<nemesis_cluster::cluster::Cluster>>,
    issue_id: i64,
    actor: &Actor,
) -> Vec<String> {
    let cancelled = store
        .get_issue(issue_id)
        .map(|i| i.status == IssueStatus::Cancelled)
        .unwrap_or(false);
    if cancelled {
        // 依赖闸只认 done 且状态机无 reopen——依赖取消后 dependents
        // 永远无法派发（死链）。级联阻塞让死链显形：下游冻结（Blocked）
        // + 各自留痕 + 父单经 sync_parent_status 缺口快照（批 2 反转：
        // 环节不可抹除——不取消、只阻塞，上游恢复或人工放行后重派）。
        // F-：级联边 = 依赖边 ∪ 父子边（见 cascade_block_dependents）。
        cascade_block_dependents(store, cluster, issue_id, actor)
    } else {
        match store.dependents_of(issue_id) {
            Ok(deps) => {
                for dep_id in deps {
                    // B2.4 编排穿透收敛：候选投影（matcher 单一入口）+ 执行
                    // 面解析 + 核心 subissue pub API（集群缺席 = 空候选自然
                    // 停车，同薄壳裁定）。
                    let candidates = cluster
                        .map(|c| super::dispatch::matcher_candidates(store, c))
                        .unwrap_or_default();
                    let backend_of = |t: &str| {
                        cluster.and_then(|c| {
                            super::dispatch::resolve_remote_backend(t, Some(c), store)
                        })
                    };
                    if let Err(e) = nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
                        super::dispatch::live_board_config().as_ref(),
                        store,
                        &candidates,
                        &backend_of,
                        &crate::handlers::experts::live_experts_roster(),
                        dep_id,
                        actor,
                        true,
                    ) {
                        tracing::warn!("[Board] 补派子单 {dep_id} 失败：{e}");
                    }
                }
            }
            Err(e) => tracing::warn!("[Board] dependents_of({issue_id}) 查询失败：{e}"),
        }
        Vec::new()
    }
}

/// 下行 task_cancel（fire-and-forget，30s 超时）：`issue.cancel` 在途取消
/// 与级联阻塞在途连带终结（[`cascade_block_dependents`]）共用的单一出口。
/// 送达失败不
/// 影响 A 侧终态（worker 回报被写回幂等早退兜住），评论留痕；RPC client
/// 不可用时 warn 放弃（best-effort，不阻断取消本体）。
#[cfg(feature = "cluster")]
/// pub：replan 执行臂（nemesisbot `board_replan.rs`）跨 crate 共用（同
/// `dispatch_issue_core`/`confirm_plan`/`cascade_block_dependents` 先例）
/// 取消建议动作命中在途派发时必须走同一下行取消出口，不得另搓第二套
///
pub fn spawn_task_cancel(
    store: &Arc<BoardStore>,
    cluster: &Arc<nemesis_cluster::cluster::Cluster>,
    issue_id: i64,
    worker_id: &str,
    task_id: &str,
) {
    // 本地派发（target="self"）没有远端任务可取消：RPC 对 "self" 只会
    // peer unresolvable + 误导性失败评论。本地执行体不受 cancel 打断
    //（跑完即止），写回终态幂等守卫保证派发行一致性——诚实跳过。
    if worker_id == "self" {
        tracing::info!("[Board] task_cancel 跳过（本地派发无远端任务）：task_id={task_id}");
        return;
    }
    let Some(rpc_client) = cluster.rpc_client_arc() else {
        tracing::warn!("[Board] task_cancel 未下发（RPC client 不可用）：task_id={task_id}");
        return;
    };
    let request = nemesis_cluster::rpc_types::RPCRequest {
        id: format!("cancel-{task_id}"),
        action: nemesis_cluster::rpc_types::ActionType::Custom("task_cancel".to_string()),
        payload: serde_json::json!({ "task_id": task_id }),
        source: cluster.node_id().to_string(),
        target: Some(worker_id.to_string()),
    };
    let store = store.clone();
    let worker_id = worker_id.to_string();
    let task_id = task_id.to_string();
    tokio::spawn(async move {
        let timeout = std::time::Duration::from_secs(30);
        match rpc_client
            .call_with_timeout(&worker_id, request, timeout)
            .await
        {
            Ok(_) => {
                tracing::info!("[Board] task_cancel delivered (task_id={task_id})");
            }
            Err(e) => {
                tracing::warn!("[Board] task_cancel send failed (task_id={task_id}): {e}");
                if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                    issue_id,
                    author: nemesis_board::Actor::system("board"),
                    content: format!("⛔ 取消指令送达失败（{e}），worker 端可能仍在执行"),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    tracing::warn!("[Board] 系统评论落库失败：{ce}（流程照常，人工可见性受损）");
                }
            }
        }
    });
}

/// 级联阻塞（+ F- + SAN-08；处置链重设计批 2——反转 12-07「终局级联」
/// 决议，I1 环节不可抹除）：root 落 cancelled（人工 `issue.cancel`——流程
/// 恢复后级联落定单一出口的唯一取消来源）后，两
/// 条「挂在我身上就会死链」的边全部级联——**依赖边**（`dependents_of`：
/// 依赖我的单，依赖闸只认 done，死链显形）+ **父子边**（`list_children`：
/// planner 拆解的依赖边是兄弟链、从不指向父单，只走依赖边则 cancel 父单
/// 恒零级联，子单沦为僵尸 backlog 且补派触发器还会继续派它们空烧
/// token）。遍历统一走 [`nemesis_board::store::BoardStore::descendants`]
/// （依赖∪父子闭包，visited 防环）——**穿过终态单继续下探**：done/
/// cancelled 中间节点之下的死链同样不可派发（依赖链穿不过已完成的环
/// 节）。终态过滤在动作侧：只有非终态节点被动作。
///
/// **动作从「Cancelled 终态」改为「Blocked 冻结」**：环节是资产不是消耗
/// 品，系统自动路径永不产生 cancelled（I1；取消只能来自人工 issue.cancel
/// 对单显式动作）。下游单 → Blocked + 系统评论「⛔ 上游 {root}
/// 已取消/冻结，本单阻塞等待恢复」——上游恢复（重派/复核）或人工
/// issue.reopen / issue.status 回 todo 后重派（Blocked→Todo 状态机边，
/// 挑战恢复链先例）。冻结只按住本单及其下游，兄弟分支照常跑。
/// 在途派发连带终结（竞态守卫赢才动派发行 + 集群在则下行 task_cancel）：
/// worker 不再空烧，迟到回报被写回幂等早退兜住。
/// 每单系统评论留痕（**转移成功后**落盘，恒接在状态机自带的
/// status_change 评论之后——BUG-20261112-113 纪律）；各父单经
/// [`sync_parent_status`] 联动（Blocked 是非终态：父单垫升/缺口快照
/// 照常，不再触发如实终局）。**传导断路**：某节点转移失败（竞态输给
/// worker 完成）则其下游不再连带（与旧语义等价）。**已 Blocked 节点跳过
/// 动作**（幂等：重复取消/二次冻结不刷评论不重复在途守卫）但继续传导
/// （其下游同为死链，可见面必须完整）。返回被连带阻塞的编号列表
/// （cancel 响应体披露，不再无声）。
///
/// 恢复通路注记：`issue.reopen` 只收 cancelled（父单存活校验），Blocked
/// 的恢复走 `issue.status` 回 todo（状态机合法边；补派触发器状态闸对
/// Blocked 不动单——依赖闸放行的自动重派只扫待派态），回 todo 后落定
/// 联动/派发波按依赖闸自动派出。
///
/// pub：replan 执行臂（nemesisbot `board_replan.rs`）跨 crate 共用（同
/// `dispatch_issue_core`/`confirm_plan` 先例）——下行取消出口共用，不得
/// 另搓第二套。
#[cfg(feature = "cluster")]
pub fn cascade_block_dependents(
    store: &Arc<BoardStore>,
    cluster: Option<&Arc<nemesis_cluster::cluster::Cluster>>,
    root_id: i64,
    actor: &Actor,
) -> Vec<String> {
    let mut blocked: Vec<String> = Vec::new();
    let Ok(root_issue) = store.get_issue(root_id) else {
        return blocked;
    };
    let root_word = if root_issue.status == IssueStatus::Cancelled {
        "已取消"
    } else {
        "冻结"
    };
    let mut stopped: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for dep in store.descendants(&[root_id], DescendantEdges::CascadeUnion) {
        if dep.status.is_terminal() {
            continue;
        }
        // 已 Blocked：跳过动作（幂等——重复取消/二次冻结不刷评论），
        // 继续传导（不进 stopped：其下游仍要显形）。
        if dep.status == IssueStatus::Blocked {
            continue;
        }
        // 传导断路：任一直接上游（父单/依赖）动作失败 → 本单不再连带。
        let mut upstream_blocked = dep.parent_issue_id.is_some_and(|p| stopped.contains(&p));
        if !upstream_blocked {
            match store.dependencies_of(dep.id) {
                Ok(ups) => upstream_blocked |= ups.iter().any(|u| stopped.contains(u)),
                Err(e) => {
                    tracing::warn!("[Board] 级联阻塞 dependencies_of({}) 查询失败：{e}", dep.id)
                }
            }
        }
        if upstream_blocked {
            continue;
        }
        // 在途派发连带终结：竞态守卫（赢 = 终结派发行）→ 集群在则下行
        // task_cancel（worker 不再空烧）。输给 worker 回报/超时 sweep →
        // 不动派发行（随后的 transition 状态机会诚实拒绝）。
        if let Ok(Some(d)) = store.get_active_dispatch(dep.id) {
            match store.cancel_dispatch(&d.task_id, actor) {
                Ok(Some(_)) => {
                    if let Some(c) = cluster {
                        spawn_task_cancel(store, c, dep.id, &d.worker_id, &d.task_id);
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!("[Board] 级联阻塞 {} 在途派发终结失败：{e}", dep.number)
                }
            }
        }
        if let Err(e) = store.transition_issue(dep.id, IssueStatus::Blocked, actor) {
            tracing::warn!("[Board] 级联阻塞 {} 失败：{e}", dep.number);
            stopped.insert(dep.id);
            continue;
        }
        // 留痕在转移成功后落盘（BUG-20261112-113）：评论恒为事实，且恒
        // 接在状态机自带的 status_change 评论之后（顺序可断言）。
        if let Err(ce) = store.add_comment(nemesis_board::NewComment {
            issue_id: dep.id,
            author: nemesis_board::Actor::system("board"),
            content: format!(
                "⛔ 上游 {} {root_word}，本单阻塞等待恢复（上游恢复后人工 issue.status 回 todo 即恢复派发）",
                root_issue.number
            ),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        }) {
            tracing::warn!(
                "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                dep.id
            );
        }
        blocked.push(dep.number.clone());
        if let Some(pid) = dep.parent_issue_id
            && let Err(e) = sync_parent_status(store, pid, actor)
        {
            tracing::warn!("[Board] 级联阻塞后父单 {pid} 联动失败：{e}");
        }
    }
    blocked
}

/// `issue.cancel` 实现（cluster 编译时， per-task cancel + / 修复）：
/// 有在途派发 → 竞态守卫（只认 dispatched 态，Some=赢）→ 终态 → 下行
/// task_cancel；无在途派发（停车场单/依赖闸未放行单）→ 直接终态，集群
/// 非必需。两条路径落定后统一走 [`on_issue_settled`] 联动（父单收口 +
/// dependents 级联阻塞）——取消不再是孤岛操作。
#[cfg(feature = "cluster")]
pub(super) async fn issue_cancel(
    store: &Arc<BoardStore>,
    actor: Actor,
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let data = data.ok_or("missing data")?;
    let id = data
        .get("id")
        .and_then(|v| v.as_i64())
        .ok_or("missing field: id")?;
    let issue = store.get_issue(id)?;
    let dispatch = store.get_active_dispatch(id)?;

    // 有在途派发：集群必需 + 竞态守卫（只认 dispatched/running 态——
    // running 同样在途、可取消，worker 侧 token cancel 打断执行中任务；
    // 输掉竞态——worker 恰好回报/超时 sweep 先到——不动 issue，报错让
    // 前端刷新）。
    let mut task_id = String::new();
    if let Some(dispatch) = dispatch {
        let cluster = ctx
            .state
            .cluster
            .clone()
            .ok_or("集群未运行，无法取消（issue.cancel 需要集群）")?;
        let worker_id = dispatch.worker_id.clone();
        let tid = dispatch.task_id.clone();
        if store.cancel_dispatch(&tid, &actor)?.is_none() {
            return Err("派发已终结（worker 回报或超时），取消未生效".to_string());
        }
        task_id = tid.clone();

        // 下行取消（fire-and-forget）：B 端 gateway 收 task_cancel → abort
        // 任务。送达失败不影响 A 侧终态（worker 回报被写回幂等早退兜住），
        // 评论留痕。（与级联阻塞共用 [`spawn_task_cancel`] 单一出口。）
        spawn_task_cancel(store, &cluster, id, &worker_id, &tid);
    }

    // 状态机：→ cancelled（终态）。无在途派发时直接转（停车场单/
    // 依赖闸未放行单不需要集群参与）。
    let issue = if issue.status != IssueStatus::Cancelled {
        store.transition_issue(id, IssueStatus::Cancelled, &actor)?
    } else {
        issue
    };

    // 落定联动（父单收口 + dependents 级联阻塞）——错误只 warn，
    // 不回滚取消。：级联清单随响应披露（被连带阻塞的子单编号），不再
    // 无声——用户据此知道哪些单被按住、各自评论带恢复指引（上游恢复
    // 或人工 issue.reopen / issue.status 回 todo 后重派）。
    let cascade_blocked = on_issue_settled(store, ctx.state.cluster.as_ref(), id, &actor);

    // 取消 = 已裁决（恢复动作之一）：归档停车档案。（B2.4：归档单一
    // 真相源 = core funnel，使用点全路径直连。）
    nemesis_workflow_core::funnel::archive_handoff_best_effort(&issue.number);
    Ok(Some(serde_json::json!({
        "cancelled": true,
        "task_id": (!task_id.is_empty()).then_some(task_id),
        "cascade_blocked": cascade_blocked,
        "issue": issue_to_view(store, &issue)?,
    })))
}

/// `issue.cancel`（未编译 cluster）：取消要下行 task_cancel，无从谈起。
#[cfg(not(feature = "cluster"))]
pub(super) async fn issue_cancel(
    _store: &Arc<BoardStore>,
    _actor: Actor,
    _ctx: &RequestContext,
    _data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    Err("issue.cancel 需要集群支持（cluster feature 未编译）".to_string())
}

/// `issue.cancel_dispatch` 实现：**只撤派发、
/// 单据存活**——与 `issue.cancel`（连单终杀）互补的轻量出口。适用场景：
/// 派错节点想换人重派、worker 假死不等超时 sweep。语义：
/// - A 侧撤派发行（cancelled 终态）+ 下行 task_cancel（fire-and-forget，
///   与 issue.cancel 共用 [`spawn_task_cancel`] 单一出口）；
/// - 竞态守卫同构：赢竞态（cancel_dispatch Ok(Some)）才动账；输（worker
///   恰好回报/超时 sweep 先到）诚实报错——issue 保持写回的状态；
/// - **issue 状态不动**：留原地（in_progress 可直接重派——
///   dispatch_issue_core 状态闸放行 InProgress；转 blocked 反而挡住重派，
///   需两步操作）；
/// - 写回幂等早退兜住迟到回报（write_back_board_dispatch 对 cancelled
///   派发行 already_terminal 早退）——撤后 worker 迟到回报不会假 done；
/// - 系统评论留痕（撤回不改状态，评论是重派线索的唯一载体；评论失败
///   不回滚撤回本体，warn 留痕）。
#[cfg(feature = "cluster")]
pub(super) async fn issue_cancel_dispatch(
    store: &Arc<BoardStore>,
    actor: Actor,
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let data = data.ok_or("missing data")?;
    let id = data
        .get("id")
        .and_then(|v| v.as_i64())
        .ok_or("missing field: id")?;
    let issue = store.get_issue(id)?;
    let dispatch = store
        .get_active_dispatch(id)?
        .ok_or_else(|| "该 issue 无在途派发（未派发或已终结）".to_string())?;

    // 竞态守卫：只认 dispatched/running 态；输（worker 恰好回报/超时 sweep
    // 先到）= 派发已终结，诚实报错让前端刷新（对齐 issue.cancel）。
    if store.cancel_dispatch(&dispatch.task_id, &actor)?.is_none() {
        return Err("派发已终结（worker 回报或超时），撤回未生效".to_string());
    }

    // 下行取消（fire-and-forget）：集群缺席（理论不可达——派发本身需要
    // 集群）退化为仅本地撤回 + warn，不炸撤回本体。
    if let Some(cluster) = ctx.state.cluster.as_ref() {
        spawn_task_cancel(store, cluster, id, &dispatch.worker_id, &dispatch.task_id);
    } else {
        tracing::warn!(
            "[Board] cancel_dispatch: 集群未装配，task_cancel 未下行（task_id={})",
            dispatch.task_id
        );
    }

    // 留痕（best-effort）：撤回不改 issue 状态，评论是重派线索的唯一载体。
    if let Err(e) = store.add_comment(nemesis_board::NewComment {
        issue_id: id,
        author: nemesis_board::Actor::system("board"),
        content: format!(
            "⏹ 派发已撤回（worker={}，task_id={}）：单据保留，可直接重新派发。",
            dispatch.worker_id, dispatch.task_id
        ),
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    }) {
        tracing::warn!("[Board] cancel_dispatch 留痕评论失败（issue={id}）：{e}");
    }

    Ok(Some(serde_json::json!({
        "cancelled_dispatch": true,
        "task_id": dispatch.task_id,
        "issue": issue_to_view(store, &issue)?,
    })))
}

/// `issue.cancel_dispatch`（未编译 cluster）：与 issue.cancel 同构——无
/// 集群编译形态下不存在在途派发（派发本身需要集群）。
#[cfg(not(feature = "cluster"))]
pub(super) async fn issue_cancel_dispatch(
    _store: &Arc<BoardStore>,
    _actor: Actor,
    _ctx: &RequestContext,
    _data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    Err("issue.cancel_dispatch 需要集群支持（cluster feature 未编译）".to_string())
}
