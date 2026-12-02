//! board_wait_tool 单测（等待事件化 2026-12-02）：args parse 纯函数穷举 +
//! 阻塞等待三臂（事件唤醒 / self·system 过滤 / 超时诚实）+ 跨进程轮询兜底
//! + min_tier/操作投影契约。等待类测试全部注入短间隔/短预算（不真等 5s）。

use super::*;
use nemesis_agent::r#loop::Tool as _;
use nemesis_board::assignment::Actor;
use nemesis_board::models::{CommentType, NewComment};
use std::time::Duration;

const FAST_POLL: Duration = Duration::from_millis(50);

fn temp_store(tag: &str) -> (std::path::PathBuf, Arc<nemesis_board::BoardStore>) {
    let dir = std::env::temp_dir().join(format!(
        "nb_board_wait_tool_{tag}_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    (dir, store)
}

fn worker_tool(store: Arc<nemesis_board::BoardStore>) -> BoardWaitTool {
    BoardWaitTool::new(store, "worker:proj-a")
}

fn make_issue(store: &nemesis_board::BoardStore, title: &str) -> nemesis_board::Issue {
    store
        .create_issue(nemesis_board::models::NewIssue {
            title: title.to_string(),
            creator: Actor::admin("test"),
            ..Default::default()
        })
        .expect("create issue")
}

fn admin_comment(store: &nemesis_board::BoardStore, issue_id: i64, content: &str) {
    store
        .add_comment(NewComment {
            issue_id,
            author: Actor::admin("zoo"),
            content: content.to_string(),
            parent_id: None,
            ctype: CommentType::Discussion,
        })
        .expect("add comment");
}

// ---------------- parse 穷举 ----------------

#[test]
fn parse_post_happy() {
    let cmd = parse_board_wait_args(r#"{"action":"post","issue":"NB-5","content":"@all 请评审"}"#)
        .expect("post args must parse");
    assert_eq!(
        cmd,
        BoardWaitCommand::Post {
            issue_ref: "NB-5".into(),
            content: "@all 请评审".into()
        }
    );
}

#[test]
fn parse_post_rejects_empty_content() {
    assert!(parse_board_wait_args(r#"{"action":"post","issue":"NB-5"}"#).is_err());
    assert!(parse_board_wait_args(r#"{"action":"post","issue":"NB-5","content":"  "}"#).is_err());
}

#[test]
fn parse_wait_default_and_clamp() {
    let w = |args: &str| match parse_board_wait_args(args).expect("wait must parse") {
        BoardWaitCommand::Wait {
            issue_ref: _,
            timeout_secs,
        } => timeout_secs,
        other => panic!("expected Wait, got {other:?}"),
    };
    // 缺省 = DEFAULT_WAIT_TIMEOUT_SECS。
    assert_eq!(
        w(r#"{"action":"wait","issue":"NB-5"}"#),
        DEFAULT_WAIT_TIMEOUT_SECS
    );
    // 显式透传。
    assert_eq!(
        w(r#"{"action":"wait","issue":"NB-5","timeout_secs":300}"#),
        300
    );
    // 下限钳 1（0/负数非法或钳下限）；上限钳 MAX。
    assert_eq!(w(r#"{"action":"wait","issue":"NB-5","timeout_secs":0}"#), 1);
    assert_eq!(
        w(r#"{"action":"wait","issue":"NB-5","timeout_secs":99999999}"#),
        MAX_WAIT_TIMEOUT_SECS
    );
    // 非整数诚实报错。
    assert!(
        parse_board_wait_args(r#"{"action":"wait","issue":"NB-5","timeout_secs":"soon"}"#).is_err()
    );
}

#[test]
fn parse_requires_action_and_issue() {
    assert!(parse_board_wait_args(r#"{}"#).is_err());
    assert!(parse_board_wait_args(r#"{"action":"wait"}"#).is_err());
    assert!(parse_board_wait_args(r#"{"action":"dance","issue":"NB-5"}"#).is_err());
    assert!(parse_board_wait_args(r#"{"action":"post","issue":"NB-5","content":"x"}"#).is_ok());
}

#[test]
fn parse_issue_alias_accepted() {
    let by_number = parse_board_wait_args(r#"{"action":"wait","issue":"NB-9"}"#).unwrap();
    let by_alias = parse_board_wait_args(r#"{"action":"wait","issue_id":"9"}"#).unwrap();
    let ref_of = |c: BoardWaitCommand| match c {
        BoardWaitCommand::Wait { issue_ref, .. } => issue_ref,
        other => panic!("expected Wait, got {other:?}"),
    };
    assert_eq!(ref_of(by_number), "NB-9");
    assert_eq!(ref_of(by_alias), "9");
}

// ---------------- 阻塞等待三臂 ----------------

#[tokio::test]
async fn wait_wakes_on_inprocess_reply_within_budget() {
    let (_dir, store) = temp_store("wake");
    let issue = make_issue(&store, "等评审");

    let me = Actor::agent("worker:proj-a");
    let store2 = store.clone();
    let issue_id = issue.id;
    // 稍后从同进程另一份 Arc 写回复（模拟 Dashboard 评论）——事件臂秒级醒。
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        admin_comment(&store2, issue_id, "评审意见：改一下标题");
    });

    let started = std::time::Instant::now();
    let out = wait_for_replies(&store, &issue, &me, 30, FAST_POLL)
        .await
        .expect("wait must succeed");
    writer.await.expect("writer task");

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "事件臂应秒级醒"
    );
    assert!(
        out.contains("评审意见：改一下标题"),
        "唤醒文本带回复全文: {out}"
    );
    assert!(out.contains("admin/zoo"), "唤醒文本带作者: {out}");
}

#[tokio::test]
async fn wait_ignores_self_and_system_comments_then_times_out() {
    let (_dir, store) = temp_store("selfsys");
    let issue = make_issue(&store, "自评过滤");

    let me = Actor::agent("worker:proj-a");
    let store2 = store.clone();
    let issue_id = issue.id;
    // 自己的邀请评论 + system 机械写入——都不应唤醒。
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        store2
            .add_comment(NewComment {
                issue_id,
                author: Actor::agent("worker:proj-a"), // self
                content: "@all 请评审".to_string(),
                parent_id: None,
                ctype: CommentType::Discussion,
            })
            .expect("self comment");
        store2
            .add_comment(NewComment {
                issue_id,
                author: Actor::system("board"),
                content: "⚠ 停车注记".to_string(),
                parent_id: None,
                ctype: CommentType::System,
            })
            .expect("system comment");
    });

    let started = std::time::Instant::now();
    let out = wait_for_replies(&store, &issue, &me, 1, FAST_POLL)
        .await
        .expect("timeout is an honest result, not an error");
    writer.await.expect("writer task");

    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "过滤评论不应唤醒——应睡满预算（实际 {:?}）",
        started.elapsed()
    );
    assert!(out.contains("等待超时"), "超时诚实文本: {out}");
    assert!(out.contains("评审不足"), "超时文本指向定稿分支: {out}");
}

#[tokio::test]
async fn wait_timeout_honest_text_carries_budget() {
    let (_dir, store) = temp_store("timeout");
    let issue = make_issue(&store, "无人回复");

    let started = std::time::Instant::now();
    let out = wait_for_replies(&store, &issue, &Actor::agent("worker:x"), 1, FAST_POLL)
        .await
        .expect("timeout is an honest result");
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert!(out.contains("1s"), "超时文本带预算: {out}");
    assert!(out.contains("无新回复"), "超时文本定性: {out}");
}

#[tokio::test]
async fn wait_poll_arm_catches_cross_process_write() {
    // 跨进程兜底臂：**独立 store 实例**（模拟 CLI 短命进程）写同 db 文件——
    // 本进程 notify 不触发，轮询臂增量查捞起。
    let (dir, store) = temp_store("crossproc");
    let issue = make_issue(&store, "CLI 回复");

    let db_path = dir.join("board.db");
    let issue_id = issue.id;
    let writer = std::thread::spawn(move || {
        // 独立连接 = 模拟另一进程（不经本进程 store/注册表）。
        let cli_store = nemesis_board::BoardStore::open(&db_path, "NB").expect("cli store");
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("rt")
            .block_on(async {
                tokio::time::sleep(Duration::from_millis(200)).await;
            });
        cli_store
            .add_comment(NewComment {
                issue_id,
                author: Actor::admin("zoo"),
                content: "CLI 补充的评审意见".to_string(),
                parent_id: None,
                ctype: CommentType::Discussion,
            })
            .expect("cli comment");
    });

    let out = wait_for_replies(
        &store,
        &issue,
        &Actor::agent("worker:proj-a"),
        30,
        FAST_POLL,
    )
    .await
    .expect("poll arm must catch");
    writer.join().expect("writer thread");

    assert!(
        out.contains("CLI 补充的评审意见"),
        "轮询兜底臂应捞起跨进程写入: {out}"
    );
}

#[tokio::test]
async fn wait_anchor_excludes_preexisting_comments() {
    // 增量锚：注册前已存在的评论（含他人评论）不触发——只等新回复。
    let (_dir, store) = temp_store("anchor");
    let issue = make_issue(&store, "历史评论");
    admin_comment(&store, issue.id, "历史评论（注册前已在场）");

    let out = wait_for_replies(&store, &issue, &Actor::agent("worker:x"), 1, FAST_POLL)
        .await
        .expect("honest result");
    assert!(
        !out.contains("历史评论（注册前已在场）"),
        "锚前评论不得唤醒: {out}"
    );
    assert!(out.contains("等待超时"), "应走超时臂: {out}");
}

// ---------------- post action ----------------

#[tokio::test]
async fn post_lands_discussion_comment_with_worker_identity() {
    let (_dir, store) = temp_store("post");
    let issue = make_issue(&store, "发邀请");
    let tool = worker_tool(store.clone());

    let out = tool
        .execute(
            &format!(
                r#"{{"action":"post","issue":"{}","content":"@all 请评审变体"}}"#,
                issue.id
            ),
            &test_context(),
        )
        .await
        .expect("post must succeed");

    assert!(out.contains("已发布讨论评论"), "post 确认文本: {out}");
    assert!(out.contains("action=wait"), "post 引导下一步 wait: {out}");

    let comments = store.list_comments(issue.id).expect("list");
    assert_eq!(comments.len(), 1);
    assert_eq!(
        comments[0].author,
        Actor::agent("worker:proj-a"),
        "作者=worker 身份非 admin/cli 冒名"
    );
    assert_eq!(comments[0].ctype, CommentType::Discussion);
}

#[tokio::test]
async fn post_rejects_unknown_issue_honestly() {
    let (_dir, store) = temp_store("postmiss");
    let tool = worker_tool(store);
    let err = tool
        .execute(
            r#"{"action":"post","issue":"NB-9999","content":"x"}"#,
            &test_context(),
        )
        .await
        .expect_err("unknown issue must error honestly");
    assert!(err.contains("not found"), "诚实报错: {err}");
}

// ---------------- 契约面（tier / 操作投影 / 唤醒后自过滤一致性） ----------------

#[test]
fn min_tier_is_normal() {
    let (_dir, store) = temp_store("tier");
    let tool = worker_tool(store);
    assert_eq!(tool.min_tier(), Some("normal"));
}

#[test]
fn operation_projection_post_waits() {
    let (_dir, store) = temp_store("op");
    let tool = worker_tool(store);
    let ov = |args: &str| tool.operation_override(args);
    let post = ov(r#"{"action":"post","issue":"NB-1","content":"x"}"#).expect("post projects");
    assert_eq!(post.op_type, "file_write");
    let wait = ov(r#"{"action":"wait","issue":"NB-1"}"#).expect("wait projects");
    assert_eq!(wait.op_type, "internal");
    // 畸形 args = None → 静态表兜底（宁过勿漏）。
    assert!(ov(r#"not json"#).is_none());
    assert!(ov(r#"{"action":"dance"}"#).is_none());
}

#[tokio::test]
async fn post_then_wait_does_not_wake_on_own_post() {
    // 全链铁证：post（自己的邀请评论落库触发 notify）→ wait——自己身份
    // 不唤醒（accept_comment self 过滤在 notify 臂真实生效）。
    let (_dir, store) = temp_store("postwait");
    let issue = make_issue(&store, "发后等");
    let tool = worker_tool(store.clone());

    tool.execute(
        &format!(
            r#"{{"action":"post","issue":"{}","content":"@all 请评审"}}"#,
            issue.id
        ),
        &test_context(),
    )
    .await
    .expect("post");

    let out = wait_for_replies(&store, &issue, &Actor::agent("worker:proj-a"), 1, FAST_POLL)
        .await
        .expect("honest result");
    assert!(
        !out.contains("@all 请评审"),
        "自己的邀请评论不得唤醒自己: {out}"
    );
    assert!(out.contains("等待超时"));
}

// ---- RequestContext 极简构造（仅 execute 签名占位；本测试不消费会话态）----

fn test_context() -> RequestContext {
    RequestContext::new("test", "chat", "tester", "sess")
}
