//! git 环节封存内核（专家自动阶梯与环节封存计划 目标二）。
//!
//! **统一铁律（用户拍板，最高优先约束）**：本地档与集群档共用唯一实现，
//! 装配侧只投影参数（exec_root + issue 快照 + 结论摘要），对齐
//! `dispatch_subissue_auto_core` 混源形态先例（core 统一编排 + 装配侧候选
//! 投影）。严禁装配侧各写一套 git 序列。
//!
//! 语义：每笔子单验收 PASS（auto accept 或人工确认）→ 执行根立即 commit
//! （msg = `NB-<N> <标题>；<验收结论摘要>；worker=<执行者>`，一行）；父单
//! 收口 = 里程碑 commit（无新改动时 `--allow-empty` 打标——内核恒打
//! commit，staged 为空自动 empty，环节链在 git log 完整可溯）。评论回填
//! `📦 已封存 commit <sha8>：NB-<N> <标题>`——回溯按名回查执行根 git log。
//!
//! 回滚语义：revert（反向 commit，历史保留）而非 reset（抹历史）。
//!
//! 实现形态：git CLI spawn（PATH 在场即用；零新依赖——workflow-core 不引
//! git2，保持轻编译）。幂等 init 同 bot 侧 `ensure_exec_repo` 纪律：init +
//! 钉 `core.autocrlf=false`（字节保真）+ 写仓库本地排除面。排除面单一真相
//! 源 = `nemesis-path::is_workspace_ignored` 表（本模块投影为 `.git/info/
//! exclude` 行——git CLI 无 add 回调，必须文件形态生效）+ exec 管线自产物
//! 两行（`.baseline.json` / `_debug/`，与 bot 侧 `EXEC_REPO_EXCLUDE` 同面）。
//!
//! 并发：项目级 commit 串行锁（同执行根多单并发验收排队封存，防环节分界
//! 交错——commit 顺序 = 验收顺序）。锁键 = canonicalize 后的 exec_root。
//!
//! 失败语义：诚实显形——失败写系统评论「📦 环节封存失败：<原因>」后返回
//! Err，装配侧 warn 不反噬验收链（封存是证据面增强，不是验收的闸门）。
//! 幂等防重（BUG-20261217-030 判据收窄）：最后一条 📦 封存评论之后无 ↩️
//! 回滚评论 = 当前封存有效，settle 面重入返回 `Ok(None)` 跳过（reopen→done
//! 不重复打；失败评论不含该字样，失败后修复原因重试合法）；回滚晚于最后
//! 封存 = 环节已回滚，允许重新封存。修订批次面经 [`SealDedup::EveryBatch`]
//! 每批必封。判据只在系统评论里匹配标记字样（BUG-20261218-034：引用型
//! 评论不毒化防重/回滚定位，[`last_valid_seal_comment`] 单一真相源）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nemesis_board::store::BoardStore;

/// 封存请求（装配侧投影：exec_root 由 web 侧 `Project.directory` 单点
/// 裁决——显式目录 = 用户项目工作区（本地档）；不填 = 自动分配
/// `<workspace>/board-projects/<安全化项目名>/`（集群档 A 端档案目录，
/// worker 变更集经 git2 合并管线汇聚于此）。summary/worker 由装配侧从
/// 验收上下文取）。
pub struct SealRequest<'a> {
    /// 执行根（封存对象仓库）。装配侧必须保证**不是主 workspace**——主
    /// workspace 是 bot 自身工作区（可能是用户仓库），绝不对它 add -A。
    /// 集群档语义注记：档案合并管线（nemesis-board `git_repo`，git2）已
    /// 把该目录 git 化且每次合并即 commit（author=nemesis-board）——封存
    /// commit 叠加其上作环节标记（staged 恒空 = empty 臂）；本地档封存
    /// commit 则承载环节实际增量。
    pub exec_root: &'a Path,
    /// 单号（`Issue.number`，"NB-3" 形态，照写进 msg 首段）。
    pub issue_number: &'a str,
    /// 单标题（msg 第二段；单行清洗由内核做）。
    pub issue_title: &'a str,
    /// 验收结论摘要（msg 第三段；装配侧投影：auto accept = 验收理由首条，
    /// 人工确认 = 评论摘录或缺省「人工确认验收通过」）。
    pub summary: &'a str,
    /// 执行者（`assignee_id` 照写：`expert:<slug>` / `self` / 节点名）。
    pub worker: &'a str,
}

/// 封存产物（评论回填 + 装配侧日志消费）。
#[derive(Debug)]
pub struct SealOutcome {
    /// 全长 commit SHA。
    pub commit_sha: String,
    /// 短 SHA（前 8 位，评论回填形态）。
    pub short_sha: String,
    /// true = 里程碑臂（staged 为空，`--allow-empty` 打标）。
    pub empty: bool,
    /// 本环节入库文件数（staged 列表行数；empty 臂 = 0）。
    pub files_changed: usize,
}

/// 项目级 commit 串行锁表（键 = canonicalize 后的 exec_root）。
fn seal_locks() -> &'static parking_lot::Mutex<HashMap<PathBuf, Arc<parking_lot::Mutex<()>>>> {
    static LOCKS: std::sync::OnceLock<
        parking_lot::Mutex<HashMap<PathBuf, Arc<parking_lot::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    LOCKS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

/// 取执行根的串行锁 Arc（先短持外层表锁取/插，再长持内层锁——标准双锁）。
fn seal_lock_for(root: &Path) -> Arc<parking_lot::Mutex<()>> {
    let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut m = seal_locks().lock();
    m.entry(key)
        .or_insert_with(|| Arc::new(parking_lot::Mutex::new(())))
        .clone()
}

/// git CLI 单调用（cwd=root；stderr 携带进错误；Windows 钉 CREATE_NO_WINDOW
/// 防闪窗——与 bot 侧 spawn 纪律同源）。
/// git 子进程硬顶（BUG-20261215-024）：消费链（WSAPI `issue.status` →
/// `on_issue_settled` → seal）在 gateway tokio worker 同步执行——`git add -A`
/// 全树扫描秒-分钟级 + 挂死无界阻塞 = worker 吊死。120s 硬顶（大树 add
/// 上界）+ kill 收割；测试态 2s（回归锁驱动）。
#[cfg(not(test))]
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
#[cfg(test)]
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    git_program("git", root, args)
}

/// [`git`] 的程序可注入形态（回归锁用 fake 挂死进程驱动超时臂；生产恒 "git"）。
fn git_program(program: &str, root: &Path, args: &[&str]) -> Result<String, String> {
    use std::io::Read as _;
    let mut cmd = std::process::Command::new(program);
    cmd.current_dir(root).args(args);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("git 进程启动失败（PATH 无 git？）: {e}"))?;
    // BUG-20261221-035：spawn 后**立刻**并行 drain 两管道（read_to_end 线程）。
    // 原形态轮询 try_wait 全程不读管道：git 输出超过 OS 管道缓冲区
    //（Windows 匿名管道 ~64KB——首封存 `ls-files --cached` 对千文件级执行
    // 根输出数百 KB）时子进程阻塞在写、永不退出，父进程在 try_wait 空转至
    // GIT_TIMEOUT 误判「挂死」kill——大索引仓库封存假超时常态化，且同步
    // 消费链（WSAPI issue.status → on_issue_settled → seal）每次烧满
    // 120s tokio worker。drain 线程在子进程退出/被杀（管道 EOF）后收敛。
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_drain = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_drain = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    // 超时收敛（BUG-20261215-024）：sync 上下文的 wait_timeout 标准形态——
    // try_wait 轮询 + deadline 到点 kill 收割。挂死进程不得吊死消费链
    // （WSAPI issue.status → on_issue_settled → seal 在 gateway tokio
    // worker 同步执行）。
    let deadline = std::time::Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // kill 后管道 EOF，drain 线程收敛；join 回收（不 detach）。
                    let _ = stdout_drain.join();
                    let _ = stderr_drain.join();
                    return Err(format!(
                        "git {} 超时（{GIT_TIMEOUT:?} 无退出，挂死进程已收割）——\
                         检查执行根文件系统/索引锁状态后重试",
                        args.join(" ")
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                // wait Err：句柄状态不明，kill 兜底收敛 EOF 后回收 drain
                // （原形态此处直接上抛 = 子进程 + drain 线程双泄漏）。
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_drain.join();
                let _ = stderr_drain.join();
                return Err(format!("git wait 失败: {e}"));
            }
        }
    };
    let stdout_bytes = stdout_drain.join().unwrap_or_default();
    let stderr_bytes = stderr_drain.join().unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "git {} 失败: {}",
            args.join(" "),
            String::from_utf8_lossy(&stderr_bytes).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&stdout_bytes).to_string())
}

/// 仓库本地排除面内容（`.git/info/exclude`）。
///
/// 单一真相源纪律：生态缓存目录/扩展名**投影自**
/// [`nemesis_path::WORKSPACE_IGNORED_DIRS`] / [`nemesis_path::WORKSPACE_IGNORED_EXTS`]
/// （与 exec 基线仓库 add 回调同一真相源——两形态（回调剪枝/文件排除）
/// 内容恒一致）；`.baseline.json` / `_debug/` 是 exec 管线自产物（与 bot 侧
/// `EXEC_REPO_EXCLUDE` 同面）。git CLI 的 `add -A` 无回调，排除必须以文件
/// 形态生效；写入为幂等**追加**（marker 去重，见
/// [`SEAL_EXCLUDE_MARKER`]，BUG-20261221-036）——既有 exclude（含 exec
/// 基线仓库的两行版）被保留并追加本超集，语义兼容（基线捕获侧回调照常
/// 剪枝，双保险不受影响）。
/// 排除面幂等追加标记（BUG-20261221-036）：`.git/info/exclude` 里出现该行
/// = 封存排除块已在场，追加跳过——既有内容（用户私有本地忽略清单）永不
/// 覆写。
pub(crate) const SEAL_EXCLUDE_MARKER: &str =
    "# === nemesisbot seal exclusions (idempotent append marker) ===";

pub fn seal_exclude_content() -> String {
    let mut s = String::from(
        "# nemesisbot 看板环节封存：管线自产物 + 生态缓存排除。\n\
         # 生态缓存目录/扩展名投影自 is_workspace_ignored 表（单一真相源）；\n\
         # 前两行与 exec 基线仓库同面（管线自产物）。\n",
    );
    s.push_str(SEAL_EXCLUDE_MARKER);
    s.push('\n');
    s.push_str(".baseline.json\n_debug/\n");
    for d in nemesis_path::WORKSPACE_IGNORED_DIRS {
        s.push_str(d);
        s.push_str("/\n");
    }
    for e in nemesis_path::WORKSPACE_IGNORED_EXTS {
        s.push_str("*.");
        s.push_str(e);
        s.push('\n');
    }
    s
}

/// 单行清洗（commit msg 是单行：换行 → 空格 + 空白折叠）。
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 幂等就绪执行根仓库：init（未 git 化时）+ 钉 `core.autocrlf=false`（仅限
/// 本函数 init 的新仓库）+ 排除面幂等追加。`.git` 为**文件**形态（linked
/// worktree/submodule 链接指针）= Err（init/open 语义歧义，同 bot 侧
/// `ensure_exec_repo` 裁决，不碰）。
fn ensure_repo(root: &Path) -> Result<(), String> {
    let dot_git = root.join(".git");
    if dot_git.exists() && !dot_git.is_dir() {
        return Err(format!(
            ".git 为文件形态（worktree 链接？），封存仓库不可用：{}",
            dot_git.display()
        ));
    }
    // BUG-20261221-036：autocrlf 钉扎只发生在本函数 init 的新封存仓库——
    // 既有仓库（用户注册的项目目录可能就是现成 git 仓库）是用户资产，
    // 改写其行尾配置 = 未请求的仓库变异；新仓库钉 false 防全局
    // autocrlf=true 把 CRLF 归一进对象库。
    if !dot_git.is_dir() {
        git(root, &["init"])?;
        git(root, &["config", "core.autocrlf", "false"])?;
    }
    // 排除面：幂等**追加**（marker 去重），绝不覆写——既有仓库的
    // info/exclude 是用户私有本地忽略清单（git 不入库、无副本），覆写
    // = 不可恢复数据丢失。旧版全量覆写形态遗留的无 marker 块会被再追加
    // 一份（模式重复在 git 语义下无害）。
    let info_dir = dot_git.join("info");
    std::fs::create_dir_all(&info_dir).map_err(|e| format!("封存排除面目录创建失败: {e}"))?;
    let exclude_path = info_dir.join("exclude");
    let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
    if !existing.contains(SEAL_EXCLUDE_MARKER) {
        let mut merged = existing;
        if !merged.is_empty() && !merged.ends_with('\n') {
            merged.push('\n');
        }
        merged.push_str(&seal_exclude_content());
        std::fs::write(&exclude_path, merged).map_err(|e| format!("封存排除面写入失败: {e}"))?;
    }
    Ok(())
}

/// 防重模式（装配面按消费语义选型；git 序列仍唯一实现——统一铁律不动）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealDedup {
    /// 幂等防重（settle 面）：当前封存有效（最后 📦 后无 ↩️）= `Ok(None)`
    /// 跳过——reopen→done 重入不重复打。
    SkipIfSealed,
    /// 每批必封（修订批次面，BUG-20261217-030 面 B）：每批修订生效 =
    /// 新变更集 = 新环节 commit。同批重入的防御交给变更检测本身（同内容
    /// 重入 = 空 staged → 里程碑臂 `--allow-empty` 打标，可观测非静默）。
    EveryBatch,
}

/// 当前有效封存评论判定（防重判据与回滚 sha 定位共用，BUG-20261218-034
/// 起单一真相源）：只在**系统评论**（`CommentType::System`，内核以
/// system/board 身份写入的封存回填/回滚留痕）里匹配标记字样——worker/
/// 用户/其他 agent 评论引用「📦 已封存 commit」「↩️ 环节封存回滚」字样
/// （LLM 转述、人工回复的真实形态）不构成封存事实。无作者过滤的旧判据
/// 会把防重毒化（真实交付被静默 `Ok(None)` 跳过；回滚后引用评论使 030
/// 面 A 缺借引用复活）、把回滚 sha 定位到任意引用文本。
/// 返回 `Some` = 最后一条 📦 之后（id 序）无 ↩️ = 当前封存有效。
pub fn last_valid_seal_comment(
    comments: &[nemesis_board::Comment],
) -> Option<&nemesis_board::Comment> {
    let is_system = |c: &nemesis_board::Comment| c.ctype == nemesis_board::CommentType::System;
    let seal_c = comments
        .iter()
        .rev()
        .find(|c| is_system(c) && c.content.contains("📦 已封存 commit"))?;
    let rolled_back = comments
        .iter()
        .any(|c| c.id > seal_c.id && is_system(c) && c.content.contains("↩️ 环节封存回滚"));
    if rolled_back { None } else { Some(seal_c) }
}

/// 环节封存内核（唯一实现）。
///
/// 返回 `Ok(None)` = 幂等跳过（当前封存仍有效）；`Ok(Some)` = 封存
/// 完成（评论已回填）；`Err` = 封存失败（失败评论已落，装配侧 warn）。
pub fn seal_delivery_commit_core(
    store: &BoardStore,
    issue_id: i64,
    req: &SealRequest<'_>,
) -> Result<Option<SealOutcome>, String> {
    seal_delivery_commit_core_dedup(store, issue_id, req, SealDedup::SkipIfSealed)
}

/// [`seal_delivery_commit_core`] 的防重模式显式形态（修订批次面用
/// [`SealDedup::EveryBatch`]）。
pub fn seal_delivery_commit_core_dedup(
    store: &BoardStore,
    issue_id: i64,
    req: &SealRequest<'_>,
    dedup: SealDedup,
) -> Result<Option<SealOutcome>, String> {
    // 幂等防重（BUG-20261217-030 收窄判据）：「当前封存仍有效」= 最后一条
    // 📦 封存评论之后（评论 id 序）无 ↩️ 回滚评论。旧判据「存在任何 📦」
    // 把合法重封存误判为重入：audit.rollback revert 后重验收，旧 📦 在、
    // 封存已被反向 commit 抵消，新交付静默不封存（Ok(None) 零提示）。
    // BUG-20261218-034：判据再收窄到系统评论——引用型评论不毒化防重。
    if dedup == SealDedup::SkipIfSealed {
        let comments = store
            .list_comments(issue_id)
            .map_err(|e| format!("封存防重检查失败（评论读取）: {e}"))?;
        if last_valid_seal_comment(&comments).is_some() {
            return Ok(None);
        }
    }

    match seal_inner(req) {
        Ok(outcome) => {
            // 评论回填（sha8 + 环节名；无改动臂注明）。失败只 warn——
            // commit 已成，回填缺席可观测（git log 是真相源）。empty 臂
            // 两种成因同一注记：父单收口里程碑 / 集群档子单（变更已由
            // 档案管线 merge commit 收走，封存 = 环节标记）——中性文案
            // 不预设成因。
            let note = if outcome.empty {
                "（无文件改动）"
            } else {
                ""
            };
            let content = format!(
                "📦 已封存 commit {}{}：{} {}",
                outcome.short_sha,
                note,
                req.issue_number,
                one_line(req.issue_title)
            );
            if let Err(e) = store.add_comment(nemesis_board::NewComment {
                issue_id,
                author: nemesis_board::Actor::system("board"),
                content,
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!(
                    issue = %req.issue_number,
                    error = %e,
                    "[Seal] 封存评论回填失败（commit 已成，git log 为真相源）"
                );
            }
            Ok(Some(outcome))
        }
        Err(reason) => {
            // 失败诚实显形：评论（不含「已封存 commit」字样——防重不误伤
            // 合法重试）+ Err 上抛（装配侧 warn，不反噬验收链）。
            let content = format!("📦 环节封存失败：{}", one_line(&reason));
            if let Err(e) = store.add_comment(nemesis_board::NewComment {
                issue_id,
                author: nemesis_board::Actor::system("board"),
                content,
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!(
                    issue = %req.issue_number,
                    error = %e,
                    "[Seal] 封存失败评论写入失败（失败原因仅日志可见）"
                );
            }
            Err(reason)
        }
    }
}

/// 封存 git 序列（持项目锁；评论面在 `seal_delivery_commit_core` 处理）。
fn seal_inner(req: &SealRequest<'_>) -> Result<SealOutcome, String> {
    // 持锁 = MutexGuard（不是 Arc——`let _ = arc` 只 move 所有权不互斥，
    // 首版正是这个错让 init/commit 裸奔，并发测试当场咬出）。Arc 先绑定
    // 再 lock（MutexGuard 借用 Arc，临时值不能在语句内速朽）。
    let lock = seal_lock_for(req.exec_root);
    let _guard = lock.lock();
    ensure_repo(req.exec_root)?;

    // add -A（排除面已生效于 exclude 文件）。
    git(req.exec_root, &["add", "-A"])?;

    // 变化检测：有 HEAD 用 diff --cached；unborn（首封存）用 index 条目。
    let head_exists = git(req.exec_root, &["rev-parse", "--verify", "HEAD"]).is_ok();
    let staged = if head_exists {
        git(req.exec_root, &["diff", "--cached", "--name-only"])?
    } else {
        git(req.exec_root, &["ls-files", "--cached"])?
    };
    let staged_list = staged.lines().filter(|l| !l.trim().is_empty()).count();
    let empty = staged_list == 0;
    if empty && !head_exists {
        // 空目录首封存（全被排除/无文件）——无环节内容，empty 基线 commit
        // 纯污染。诚实报错（装配侧已有失败评论面）。
        return Err("执行根为空（无可封存内容），跳过首封存".to_string());
    }

    // commit msg：`NB-<N> <标题>；<摘要>；worker=<执行者>` 单行。
    let msg = format!(
        "{} {}；{}；worker={}",
        req.issue_number,
        one_line(req.issue_title),
        one_line(req.summary),
        one_line(req.worker)
    );
    let mut args: Vec<&str> = vec![
        "-c",
        "user.name=NemesisBot Board",
        "-c",
        "user.email=board@local",
        "commit",
    ];
    if empty {
        args.push("--allow-empty");
    }
    args.push("--author=NemesisBot Board <board@local>");
    args.push("-m");
    args.push(&msg);
    git(req.exec_root, &args)?;

    let commit_sha = git(req.exec_root, &["rev-parse", "HEAD"])?
        .trim()
        .to_string();
    let short_sha = commit_sha.get(..8).unwrap_or(&commit_sha).to_string();
    tracing::info!(
        issue = %req.issue_number,
        sha = %short_sha,
        empty,
        files = staged_list,
        "[Seal] 环节封存完成"
    );
    Ok(SealOutcome {
        commit_sha,
        short_sha,
        empty,
        files_changed: staged_list,
    })
}

/// 环节封存回滚内核：revert（反向 commit，历史保留）而非 reset。
///
/// `sha` 接受全 sha / 短 sha（git rev-parse 解析）。冲突 = `git revert
/// --abort` + Err（人工处理——revert 撞后续环节改动是真实可能，自动化不
/// 猜合并语义）。成功后评论留痕（回滚动作可审计）。revert commit 的
/// author/committer 钉系统身份（`-c user.name/email`，自动化动作归因 +
/// 不依赖全局 git config——机器无全局身份时 revert 照常成立）。
pub fn revert_delivery_commit_core(
    store: &BoardStore,
    issue_id: i64,
    exec_root: &Path,
    issue_number: &str,
    sha: &str,
) -> Result<String, String> {
    let lock = seal_lock_for(exec_root);
    let _guard = lock.lock();
    let dot_git = exec_root.join(".git");
    if !dot_git.is_dir() {
        return Err(format!(
            "执行根无 git 仓库（该环节可能未封存过）：{}",
            exec_root.display()
        ));
    }
    // 解析引用（短 sha / 全 sha / 非法输入统一过 rev-parse）。
    let resolve = format!("{sha}^{{commit}}");
    let full = git(exec_root, &["rev-parse", "--verify", &resolve])
        .map_err(|_| format!("引用不可解析为 commit：{sha}"))?;
    let full = full.trim().to_string();
    let reverting = git(
        exec_root,
        &[
            "-c",
            "user.name=NemesisBot Board",
            "-c",
            "user.email=board@local",
            "revert",
            "--no-edit",
            &full,
        ],
    );
    if let Err(e) = reverting {
        // 冲突/失败：abort 回净工作树（best-effort），诚实报错。
        let _ = git(exec_root, &["revert", "--abort"]);
        return Err(format!(
            "revert 失败（已 abort，需人工处理）: {}",
            one_line(&e)
        ));
    }
    let new_sha = git(exec_root, &["rev-parse", "HEAD"])?.trim().to_string();
    let old_short = full.get(..8).unwrap_or(&full).to_string();
    let new_short = new_sha.get(..8).unwrap_or(&new_sha).to_string();
    let content = format!(
        "↩️ 环节封存回滚：revert {} → 反向 commit {}（{}）",
        old_short, new_short, issue_number
    );
    if let Err(e) = store.add_comment(nemesis_board::NewComment {
        issue_id,
        author: nemesis_board::Actor::system("board"),
        content,
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    }) {
        tracing::warn!(
            issue = %issue_number,
            error = %e,
            "[Seal] revert 回滚评论写入失败（revert 已成，git log 为真相源）"
        );
    }
    tracing::info!(
        issue = %issue_number,
        reverted = %old_short,
        new = %new_short,
        "[Seal] 环节封存回滚完成（revert 非 reset，历史保留）"
    );
    Ok(new_sha)
}

#[cfg(test)]
mod tests;
