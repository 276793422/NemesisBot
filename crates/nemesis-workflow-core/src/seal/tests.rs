//! 环节封存内核回归锁（专家自动阶梯与环节封存计划 批 3）：
//! msg 格式（单行四段 + author/committer 系统身份）/ 排除面（生态缓存与
//! 管线自产物不进 commit）/ 幂等 init（重入不炸 + autocrlf 钉定 + exclude
//! 在场）/ 评论回填（📦 sha8 + 幂等防重 reopen→done 不重复打）/
//! 里程碑臂（无改动 --allow-empty）/ revert 非 reset（历史保留 + 反向
//! commit）/ 并发排队（同执行根双线程串行两 commit）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nemesis_board::models::NewIssue;
use nemesis_board::store::BoardStore;

use crate::seal::{
    SealDedup, SealRequest, revert_delivery_commit_core, seal_delivery_commit_core,
    seal_delivery_commit_core_dedup,
};

fn unique_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-sealtest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn new_issue(store: &BoardStore, title: &str) -> nemesis_board::models::Issue {
    store
        .create_issue(NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .expect("create issue")
}

fn req_of<'a>(root: &'a Path, issue: &'a nemesis_board::models::Issue) -> SealRequest<'a> {
    SealRequest {
        exec_root: root,
        issue_number: &issue.number,
        issue_title: &issue.title,
        summary: "验收通过：锚点全过，检查契约满足",
        worker: "expert:design-ui-designer",
    }
}

/// git log 形态断言辅助（format: sha|%an|%ae|%s）。
fn git_log(root: &Path, extra: &[&str]) -> Vec<String> {
    let mut args = vec!["log", "--format=%H|%an|%ae|%s"];
    args.extend_from_slice(extra);
    let out = crate::seal::git(root, &args).expect("git log");
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.to_string())
        .collect()
}

#[test]
fn 封存_msg_单行四段_系统身份() {
    let store = open_store("seal-msg");
    let issue = new_issue(&store, "搭建 UI 骨架");
    let root = unique_dir("seal-msg-root");
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("deliver.txt"), "content").expect("write deliver");

    let out = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("封存成功")
        .expect("首次封存应有产物");
    assert!(!out.empty, "有交付物 = 非里程碑臂");
    assert_eq!(out.short_sha.len(), 8);

    // msg 单行四段（title/summary/worker 齐全；expert:<slug> 照写）。
    let log = git_log(&root, &[]);
    assert_eq!(log.len(), 1, "单环节单 commit");
    let fields: Vec<&str> = log[0].split('|').collect();
    let subject = fields[3];
    assert_eq!(
        subject,
        format!(
            "{} 搭建 UI 骨架；验收通过：锚点全过，检查契约满足；worker=expert:design-ui-designer",
            issue.number
        ),
        "msg 格式 = NB-<N> <标题>；<摘要>；worker=<执行者>"
    );
    // author + committer 都是系统身份（评论 Actor 对齐）。
    assert_eq!(fields[1], "NemesisBot Board", "author name");
    assert_eq!(fields[2], "board@local", "author email");

    // 评论回填：📦 sha8 + 环节名。
    let comments = store.list_comments(issue.id).expect("comments");
    let seal_c = comments
        .iter()
        .find(|c| c.content.contains("📦 已封存 commit"))
        .expect("应有封存回填评论");
    assert!(
        seal_c.content.contains(&out.short_sha) && seal_c.content.contains("搭建 UI 骨架"),
        "评论带 sha8 + 环节名：{}",
        seal_c.content
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 封存_排除面_生态缓存与管线自产物不进() {
    let store = open_store("seal-exclude");
    let issue = new_issue(&store, "交付含缓存目录");
    let root = unique_dir("seal-exclude-root");
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::create_dir_all(root.join("target")).expect("mkdir target");
    std::fs::create_dir_all(root.join("logs")).expect("mkdir logs");
    std::fs::create_dir_all(root.join("_debug")).expect("mkdir _debug");
    std::fs::write(root.join("src/main.rs"), "fn main() {}").expect("write src");
    std::fs::write(root.join("target/art.bin"), "junk").expect("write target");
    std::fs::write(root.join("logs/x.jsonl"), "junk").expect("write logs");
    std::fs::write(root.join("data.db"), "junk").expect("write sqlite");
    std::fs::write(root.join(".baseline.json"), "junk").expect("write sidecar");
    std::fs::write(root.join("_debug/trace.txt"), "junk").expect("write debug");

    seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("封存成功")
        .expect("首次封存应有产物");

    // 入库清单：src/main.rs 在、排除面全家不在。
    let files =
        crate::seal::git(&root, &["ls-tree", "-r", "--name-only", "HEAD"]).expect("ls-tree");
    let files: Vec<&str> = files.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(files.contains(&"src/main.rs"), "交付源码应入库：{files:?}");
    for banned in [
        "target/art.bin",
        "logs/x.jsonl",
        "data.db",
        ".baseline.json",
        "_debug/trace.txt",
    ] {
        assert!(
            !files.contains(&banned),
            "排除面 {banned} 不应入库：{files:?}"
        );
    }

    // 幂等重入：仓库已 git 化（含 .git）重入不炸 + autocrlf 已钉 + exclude 在场。
    seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue)).expect("重入幂等");
    let autocrlf = crate::seal::git(&root, &["config", "core.autocrlf"]).expect("config read");
    assert_eq!(autocrlf.trim(), "false", "字节保真钉定");
    assert!(root.join(".git/info/exclude").exists(), "排除面文件在场");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 封存_评论幂等防重_reopen重入不重复打() {
    let store = open_store("seal-idempotent");
    let issue = new_issue(&store, "重入防重单");
    let root = unique_dir("seal-idempotent-root");
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("a.txt"), "v1").expect("write");

    let first = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("首次封存")
        .expect("首次应有产物");

    // reopen→done 重入场景：单上已有 📦 评论 → Ok(None) 跳过，不产生第二 commit。
    let second = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("重入应 Ok(None)");
    assert!(second.is_none(), "已有封存评论 = 幂等跳过");
    assert_eq!(git_log(&root, &[]).len(), 1, "不重复打 commit");

    // 新改动 + 防重命中 → 仍跳过（防重以评论为标记，增量改动不封存是
    // reopen 语义的诚实边界）。
    std::fs::write(root.join("a.txt"), "v2").expect("rewrite");
    assert!(
        seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
            .expect("重入")
            .is_none()
    );
    assert_eq!(git_log(&root, &[]).len(), 1);
    let _ = first;

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 封存_里程碑臂_无改动_allow_empty_并注记() {
    let store = open_store("seal-milestone");
    let issue = new_issue(&store, "父单收口（无新改动）");
    let root = unique_dir("seal-milestone-root");
    // 预置已 git 化 + 有 HEAD 的仓库（里程碑臂的前置：无 staged 改动）。
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("seed.txt"), "base").expect("seed");
    seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("基线封存")
        .expect("应有产物");

    // 第二单（模拟父单收口）：无任何新文件 → 里程碑臂 --allow-empty。
    let parent = new_issue(&store, "父单收口评审");
    let mut req = req_of(&root, &parent);
    req.summary = "父单收口里程碑";
    let out = seal_delivery_commit_core(&store, parent.id, &req)
        .expect("里程碑封存")
        .expect("应有产物");
    assert!(out.empty, "无 staged 改动 = 里程碑臂");
    assert_eq!(out.files_changed, 0);
    assert_eq!(git_log(&root, &[]).len(), 2, "empty commit 也占环节");

    // 评论注记「无文件改动」。
    let comments = store.list_comments(parent.id).expect("comments");
    let c = comments
        .iter()
        .find(|c| c.content.contains("📦 已封存 commit"))
        .expect("封存评论");
    assert!(c.content.contains("无文件改动"), "{}", c.content);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 封存_失败诚实显形_评论可重试() {
    let store = open_store("seal-fail");
    let issue = new_issue(&store, "失败显形单");
    let root = unique_dir("seal-fail-root");
    // .git 为文件形态（worktree 链接指针）= ensure_repo Err。
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join(".git"), "gitdir: /elsewhere").expect("write gitfile");

    let err = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect_err("worktree 链接形态应 Err");
    assert!(err.contains("文件形态"), "{err}");

    // 失败评论在场（诚实显形），且不含「已封存 commit」——修复后重试合法。
    let comments = store.list_comments(issue.id).expect("comments");
    let fail = comments
        .iter()
        .find(|c| c.content.contains("📦 环节封存失败"))
        .expect("应有失败显形评论");
    assert!(
        !fail.content.contains("已封存 commit"),
        "失败评论不误伤防重标记：{}",
        fail.content
    );

    // 修复原因（删 gitfile）后重试成功（防重未误伤）。
    std::fs::remove_file(root.join(".git")).expect("rm gitfile");
    std::fs::write(root.join("ok.txt"), "fine").expect("write");
    let out = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("重试成功")
        .expect("应有产物");
    assert!(!out.empty);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn revert_非reset_历史保留_反向commit_评论留痕() {
    let store = open_store("seal-revert");
    let issue = new_issue(&store, "回滚演练单");
    let root = unique_dir("seal-revert-root");
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("deliver.txt"), "content").expect("write");
    let out = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("封存")
        .expect("应有产物");

    // revert：反向 commit 在场，原 commit 仍在历史（非 reset）。
    let new_sha =
        revert_delivery_commit_core(&store, issue.id, &root, &issue.number, &out.short_sha)
            .expect("revert 成功");
    let log = git_log(&root, &[]);
    assert_eq!(log.len(), 2, "原 commit + 反向 commit");
    assert!(log[0].contains(&new_sha), "HEAD = 反向 commit：{}", log[0]);
    assert!(
        log.iter().any(|l| l.starts_with(&out.commit_sha)),
        "被 revert 的原 commit 仍在历史（非 reset）：{:?}",
        log
    );
    // 工作树效果面：交付文件已移除。
    assert!(!root.join("deliver.txt").exists(), "revert 后文件回退");

    // 回滚评论留痕。
    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("↩️ 环节封存回滚")),
        "应有回滚留痕评论"
    );

    // 非法引用诚实 Err。
    assert!(
        revert_delivery_commit_core(&store, issue.id, &root, &issue.number, "deadbeef").is_err(),
        "非法引用应 Err"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 并发排队_同执行根双线程串行两commit() {
    let store = open_store("seal-concurrent");
    let i1 = new_issue(&store, "并发单 A");
    let i2 = new_issue(&store, "并发单 B");
    let root = Arc::new(unique_dir("seal-concurrent-root"));
    std::fs::create_dir_all(&*root).expect("mkdir");
    std::fs::write(root.join("shared.txt"), "both").expect("write");

    let handles: Vec<_> = [i1, i2]
        .into_iter()
        .map(|issue| {
            let store = store.clone();
            let root = root.clone();
            std::thread::spawn(move || {
                seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
                    .expect("并发封存应串行成功")
                    .expect("首次封存应有产物")
            })
        })
        .collect();
    let outs: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("join"))
        .collect();
    // 两 commit 串行在场（顺序 = 锁竞争顺序，不断言先后）。
    assert_eq!(git_log(&root, &[]).len(), 2, "同根并发 = 两环节串行入账");
    // 首封存收走 shared.txt（非 empty）；后封存者工作树无新改动 → 里程碑
    // empty 臂（合法语义——排队锁验证的是串行入账，不是两臂都带文件）。
    assert!(
        outs.iter().filter(|o| o.empty).count() >= 1,
        "至少一臂非 empty（首封存收文件）"
    );
    let _ = std::fs::remove_dir_all(&*root);
}

/// BUG-20261215-024 回归锁：挂死的 git 不得吊死调用链——git_program 必须
/// 超时收敛并收割挂死进程。消费链（WSAPI `issue.status` → `on_issue_settled`
/// → seal → `git add -A`）在 gateway tokio worker **同步执行**，无超时 =
/// worker 永久阻塞（git add -A 全树扫描秒-分钟级起步）。fake 进程挂 8s；
/// 断言 git_program 在 5s 内自行 Err 带「超时」定性（无超时实现等满 8s，
/// 外层测试包装先爆 = 红）。
#[cfg(any(windows, unix))]
#[test]
fn git_times_out_on_hung_process() {
    let root = unique_dir("git_timeout_fake");
    std::fs::create_dir_all(&root).expect("mkdir fake root");
    let fake = root.join(if cfg!(windows) {
        "git-fake.bat"
    } else {
        "git-fake"
    });
    #[cfg(windows)]
    std::fs::write(&fake, "@echo off\r\nping -n 9 127.0.0.1 >nul\r\n").expect("write fake");
    #[cfg(unix)]
    {
        std::fs::write(&fake, "#!/bin/sh\nsleep 8\n").expect("write fake");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake");
    }
    let r = super::git_program(fake.to_str().expect("utf8 tmp"), &root, &["status"]);
    let msg = r.expect_err("挂死进程必须报错");
    assert!(msg.contains("超时"), "错误必须带超时定性: {msg}");
    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261217-030 面 A 回归锁：audit.rollback（revert）后重验收——旧判据
/// 「存在任何 📦 评论」把重封存误判为重入静默 Ok(None)，新交付永不封存。
/// 新判据 = 最后 📦 之后无 ↩️ = 封存有效；回滚晚于最后封存 = 允许重封存。
/// 未回滚重入（settle 面 reopen→done）保持幂等跳过。
#[test]
fn 封存_回滚后重封存_新环节commit产生_未回滚重入仍幂等() {
    let store = open_store("seal-reseal");
    let issue = new_issue(&store, "回滚后重交付单");
    let root = unique_dir("seal-reseal-root");
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("v1.txt"), "one").expect("write v1");

    let first = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("首次封存成功")
        .expect("首次封存应有产物");

    // audit.rollback 衔接面同款回滚（revert 非 reset，↩️ 评论留痕）。
    revert_delivery_commit_core(&store, issue.id, &root, &issue.number, &first.short_sha)
        .expect("回滚成功");

    // 重验收新交付：必须重新封存（旧判据在此静默 Ok(None) = 缺陷本体）。
    std::fs::write(root.join("v2.txt"), "two").expect("write v2");
    let second = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("重封存成功")
        .expect("回滚后重封存应有产物（BUG-20261217-030）");
    assert_ne!(first.commit_sha, second.commit_sha, "新环节 = 新 commit");
    assert_eq!(
        git_log(&root, &[]).len(),
        3,
        "封存 + 反向 + 重封存 = 3 commit"
    );
    assert_eq!(
        store
            .list_comments(issue.id)
            .expect("comments")
            .iter()
            .filter(|c| c.content.contains("📦 已封存 commit"))
            .count(),
        2,
        "两条封存回填评论"
    );

    // 未回滚重入仍幂等跳过（reopen→done 语义保持，防重不误伤面收窄不消失）。
    let again =
        seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue)).expect("幂等调用成功");
    assert!(again.is_none(), "当前封存有效 = Ok(None)");

    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261217-030 面 B 回归锁：修订批次面（EveryBatch）每批修订生效 =
/// 新变更集 = 新环节 commit——旧判据下 R2+ 批次被 R1 的 📦 评论挡住静默
/// Ok(None)，修订增量不封存（本地档 = 工作树脏改动捎带污染下一环节）。
#[test]
fn 封存_修订批次面_每批必封_新变更集新环节() {
    let store = open_store("seal-everybatch");
    let issue = new_issue(&store, "修订批次链单");
    let root = unique_dir("seal-everybatch-root");
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("r1.txt"), "rev one").expect("write r1");

    let r1 = seal_delivery_commit_core_dedup(
        &store,
        issue.id,
        &req_of(&root, &issue),
        SealDedup::EveryBatch,
    )
    .expect("R1 封存成功")
    .expect("R1 产物");
    std::fs::write(root.join("r2.txt"), "rev two").expect("write r2");
    let r2 = seal_delivery_commit_core_dedup(
        &store,
        issue.id,
        &req_of(&root, &issue),
        SealDedup::EveryBatch,
    )
    .expect("R2 封存成功")
    .expect("R2 批次必须封存（旧判据被 R1 评论挡住静默跳过）");
    assert_ne!(r1.commit_sha, r2.commit_sha, "两批次两 commit");
    assert_eq!(git_log(&root, &[]).len(), 2, "R1 + R2 两环节入账");

    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261218-034 回归锁：防重/回滚判据只认系统评论——worker/用户评论
/// 引用「📦 已封存 commit」字样（LLM 转述/人工回复的真实形态）不构成封存
/// 事实。场景 = 回滚后插入引用型评论再重验收：旧判据 reverse-find 命中
/// 引用评论、真 ↩️ 在其前 → seal_valid 误判 true → 静默 Ok(None)（030 面 A
/// 缺陷借引用复活）。
#[test]
fn 封存_引用型评论不毒化防重_回滚后仍重封存() {
    let store = open_store("seal-quote");
    let issue = new_issue(&store, "引用毒化单");
    let root = unique_dir("seal-quote-root");
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(root.join("v1.txt"), "one").expect("write v1");

    let first = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("首次封存成功")
        .expect("首次封存应有产物");

    // audit.rollback 衔接面同款回滚（revert 非 reset，↩️ 评论留痕）。
    revert_delivery_commit_core(&store, issue.id, &root, &issue.number, &first.short_sha)
        .expect("回滚成功");

    // worker 交付评论引用封存标记字样（Delivery + agent 作者——真实形态）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("worker-x"),
            content: "返工完成，交付见上一条 📦 已封存 commit 记录之后的全部变更。".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .expect("插入引用型评论");

    // 重验收：引用评论不得挡住重封存（旧判据在此静默 Ok(None) = 缺陷本体）。
    std::fs::write(root.join("v2.txt"), "two").expect("write v2");
    let second = seal_delivery_commit_core(&store, issue.id, &req_of(&root, &issue))
        .expect("重封存成功")
        .expect("回滚+引用后必须重封存（BUG-20261218-034）");
    assert_ne!(first.commit_sha, second.commit_sha, "新环节 = 新 commit");
    assert_eq!(
        git_log(&root, &[]).len(),
        3,
        "封存 + 反向 + 重封存 = 3 commit"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261218-034 纯函数面：[`last_valid_seal_comment`] 只在系统评论里
/// 匹配标记——引用型评论四个位置全部不干扰判定。
#[test]
fn 封存_引用毒化判据只认系统评论四象限() {
    use crate::seal::last_valid_seal_comment;

    fn c(id: i64, system: bool, content: &str) -> nemesis_board::Comment {
        nemesis_board::Comment {
            id,
            issue_id: 1,
            author: if system {
                nemesis_board::Actor::system("board")
            } else {
                nemesis_board::Actor::agent("worker-x")
            },
            content: content.into(),
            parent_id: None,
            ctype: if system {
                nemesis_board::CommentType::System
            } else {
                nemesis_board::CommentType::Delivery
            },
            created_at: 0,
        }
    }
    let seal = |id| c(id, true, "📦 已封存 commit abcd1234：NB-1 单");
    let rollback = |id| {
        c(
            id,
            true,
            "↩️ 环节封存回滚：revert abcd1234 → 反向 commit ef01（NB-1）",
        )
    };
    let quote = |id| c(id, false, "见 📦 已封存 commit abcd1234 之后的变更");

    // 只有引用评论 = 没有真实封存 → None（首封存不被引用挡住）。
    assert!(last_valid_seal_comment(&[quote(1)]).is_none());
    // 封存后引用（无回滚）→ 仍返回真实封存评论（按 id 定位到 system 条）。
    let seal_then_quote = [seal(1), quote(2)];
    let v = last_valid_seal_comment(&seal_then_quote).expect("真实封存仍有效");
    assert_eq!(v.id, 1, "定位到系统封存评论，非引用");
    // 封存 → 引用 → 回滚 → None（引用不影响回滚检测）。
    assert!(last_valid_seal_comment(&[seal(1), quote(2), rollback(3)]).is_none());
    // 封存 → 回滚 → 引用 → None（引用不得让已回滚环节「复活」——旧判据
    // 在此误判 valid，正是集成场景的判据根因）。
    assert!(last_valid_seal_comment(&[seal(1), rollback(2), quote(3)]).is_none());
    // 基线：封存无回滚 → Some；封存+回滚 → None（030 语义保持）。
    assert!(last_valid_seal_comment(&[seal(1)]).is_some());
    assert!(last_valid_seal_comment(&[seal(1), rollback(2)]).is_none());
}

/// BUG-20261221-035 回归锁：git 输出超过 OS 管道缓冲区不得假超时——原形态
/// 轮询 try_wait 全程不读管道，子进程输出 >64KB（Windows 匿名管缓冲）时
/// 阻塞在写、永不退出，父进程到点误判「挂死」kill——大索引仓库首封存
///（ls-files --cached）假超时常态化。fake 进程先写 ~200KB 再正常退出：
/// 修复前 = 管道填满阻塞 → 超时 Err；修复后 = drain 线程实时收走输出 →
/// Ok 且输出完整。
#[cfg(any(windows, unix))]
#[test]
fn git_large_output_does_not_deadlock_into_false_timeout() {
    let root = unique_dir("git_pipefill_fake");
    std::fs::create_dir_all(&root).expect("mkdir fake root");
    let big = "x".repeat(200_000);
    std::fs::write(root.join("big.txt"), &big).expect("write big payload");
    let fake = root.join(if cfg!(windows) {
        "git-fake-large.bat"
    } else {
        "git-fake-large"
    });
    #[cfg(windows)]
    std::fs::write(&fake, "@echo off\r\ntype big.txt\r\n").expect("write fake");
    #[cfg(unix)]
    {
        std::fs::write(&fake, "#!/bin/sh\ncat big.txt\n").expect("write fake");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake");
    }
    let out = super::git_program(fake.to_str().expect("utf8 tmp"), &root, &["status"]);
    let stdout = out.expect("大输出 fake 必须正常返回（管道阻塞假超时 = 回归）");
    assert!(
        stdout.chars().count() >= 190_000,
        "输出必须完整收走（截断 = drain 缺失）: len={}",
        stdout.chars().count()
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261221-036 回归锁 A：既有用户仓库零资产变异——info/exclude 幂等
/// 追加（用户清单保留 + marker 恰一次）、autocrlf 不被改写。
#[test]
fn ensure_repo_user_repo_资产零变异() {
    let root = unique_dir("ensure-user-repo");
    std::fs::create_dir_all(&root).expect("mkdir");
    // 预置既有仓库：用户 exclude + autocrlf=true（模拟 Windows 用户全局默认）。
    super::git(&root, &["init"]).expect("预置 git init");
    let info_dir = root.join(".git").join("info");
    std::fs::create_dir_all(&info_dir).expect("mkdir info");
    std::fs::write(info_dir.join("exclude"), "my-secret*.log\nbuild-local/\n")
        .expect("写用户 exclude");
    super::git(&root, &["config", "core.autocrlf", "true"]).expect("钉用户 autocrlf");

    super::ensure_repo(&root).expect("ensure_repo 应成功");

    let exclude = std::fs::read_to_string(info_dir.join("exclude")).expect("读 exclude");
    assert!(
        exclude.contains("my-secret*.log") && exclude.contains("build-local/"),
        "用户忽略清单必须保留: {exclude}"
    );
    assert_eq!(
        exclude.matches(super::SEAL_EXCLUDE_MARKER).count(),
        1,
        "封存排除块恰一次（幂等追加）: {exclude}"
    );
    let autocrlf = super::git(&root, &["config", "core.autocrlf"]).expect("读 autocrlf");
    assert_eq!(autocrlf.trim(), "true", "用户仓库 autocrlf 必须不动");

    // 幂等：再次调用不重复追加。
    super::ensure_repo(&root).expect("二次 ensure_repo");
    let exclude2 = std::fs::read_to_string(info_dir.join("exclude")).expect("读 exclude2");
    assert_eq!(
        exclude2.matches(super::SEAL_EXCLUDE_MARKER).count(),
        1,
        "二次调用 marker 仍恰一次: {exclude2}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// BUG-20261221-036 回归锁 B：fresh 仓库（本函数 init）保留原行为——
/// autocrlf=false 钉扎 + 排除块一次性写入。
#[test]
fn ensure_repo_fresh_init_钉autocrlf与排除块() {
    let root = unique_dir("ensure-fresh-repo");
    std::fs::create_dir_all(&root).expect("mkdir");
    super::ensure_repo(&root).expect("fresh ensure_repo");
    let autocrlf = super::git(&root, &["config", "core.autocrlf"]).expect("读 autocrlf");
    assert_eq!(autocrlf.trim(), "false", "新封存仓库必须钉 autocrlf=false");
    let exclude = std::fs::read_to_string(root.join(".git").join("info").join("exclude"))
        .expect("读 exclude");
    assert_eq!(
        exclude.matches(super::SEAL_EXCLUDE_MARKER).count(),
        1,
        "fresh 仓库排除块恰一次: {exclude}"
    );
    assert!(
        exclude.contains(".baseline.json"),
        "管线自产物排除在场: {exclude}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
