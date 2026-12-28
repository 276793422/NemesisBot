// — GitTool 写操作测试。
//
// 覆盖：add/commit/branch_create/checkout/restore/stash 往返（真实 temp 仓）、
// push/reset --hard 等高危动作不可达（enum 白名单外）、stash op 白名单、
// 写 action 拒绝自由 `args`（防 flag 走私）、缺参诚实报错。
// git 不在测试机时逐测试 skip（沿用 tests.rs fresh-repo 约定）。

use super::*;
use tempfile::TempDir;

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat1", "user1", "sess1")
}

/// init 一个带本地身份的 temp 仓（commit 可用），git 不可用返回 false（skip）。
fn init_repo(dir: &std::path::Path) -> bool {
    let ok = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        return false;
    }
    // 本地身份 + 关 gpgsign/autocrlf，保证 commit 在任何机器可用、
    // checkout/restore 写回的内容与提交字节一致（不受测试机全局
    // autocrlf=true 影响）。
    for cfg in [
        ["user.email", "test@example.com"],
        ["user.name", "Test"],
        ["commit.gpgsign", "false"],
        ["core.autocrlf", "false"],
    ] {
        let _ = std::process::Command::new("git")
            .args(["config", cfg[0], cfg[1]])
            .current_dir(dir)
            .output();
    }
    true
}

fn write_file(dir: &std::path::Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, content).unwrap();
}

async fn run(tool: &GitTool, args: &str) -> Result<String, String> {
    tool.execute(args, &ctx()).await
}

// --- 高危动作不可达（enum 白名单外）-----------------------------------------

#[tokio::test]
async fn dangerous_actions_are_unreachable() {
    for action in ["push", "reset", "clean", "rebase", "merge", "cherry-pick"] {
        let tmp = TempDir::new().unwrap();
        let tool = GitTool::new(tmp.path().to_string_lossy().to_string());
        let err = run(&tool, &format!(r#"{{"action":"{action}"}}"#))
            .await
            .expect_err("dangerous action must be unreachable");
        assert!(
            err.contains("not exposed"),
            "action {action} must hit the not-exposed error, got: {err}"
        );
        assert!(
            err.contains("use exec"),
            "error must redirect to exec (security pipeline), got: {err}"
        );
    }
}

#[tokio::test]
async fn stash_op_whitelist_rejects_drop_and_flags() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // drop / clear / apply / 带 flag 的自由串全部拒绝。
    for op in ["drop", "clear", "apply", "branch", "-p", "push -m sneaky"] {
        let err = run(&tool, &format!(r#"{{"action":"stash","args":"{op}"}}"#))
            .await
            .expect_err("non-whitelisted stash op must error");
        assert!(
            err.contains("unsupported stash op"),
            "op {op} must be rejected, got: {err}"
        );
    }
}

// --- 写 action 拒绝自由 args（防 flag 走私）+ 缺参诚实报错 --------------------

#[tokio::test]
async fn write_actions_reject_freeform_args_and_missing_params() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // 自由 args 在写 action 上是诚实错误（点出专用参数形状）。
    let err = run(&tool, r#"{"action":"add","args":"--dry-run ."}"#)
        .await
        .expect_err("freeform args on 'add' must error");
    assert!(err.contains("dedicated params"), "got: {err}");

    let err = run(&tool, r#"{"action":"commit","args":"--amend"}"#)
        .await
        .expect_err("--amend smuggling via args must error");
    assert!(err.contains("dedicated params"), "got: {err}");

    // 缺参 / 空参诚实报错。
    for (args_json, key) in [
        (r#"{"action":"add"}"#, "paths"),
        (r#"{"action":"add","paths":"  "}"#, "paths"),
        (r#"{"action":"commit"}"#, "message"),
        (r#"{"action":"commit","message":""}"#, "message"),
        (r#"{"action":"branch_create"}"#, "name"),
        (r#"{"action":"checkout"}"#, "ref"),
        (r#"{"action":"restore"}"#, "paths"),
    ] {
        let err = run(&tool, args_json)
            .await
            .expect_err("missing required param must error");
        assert!(
            err.contains(key),
            "error must name the missing param '{key}', got: {err}"
        );
    }
}

// --- add/commit 往返 --------------------------------------------------------

#[tokio::test]
async fn add_commit_roundtrip_shows_last_commit() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "hello.txt", "hi d1\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // add 后 status 应显示新文件。
    let added = run(&tool, r#"{"action":"add","paths":"hello.txt"}"#)
        .await
        .expect("add must succeed");
    let _ = added;
    let status = run(&tool, r#"{"action":"status"}"#).await.unwrap();
    assert!(
        status.contains("A"),
        "staged file must show as A, got: {status}"
    );

    // commit 成功 → 输出附 Last commit（hash 可）。
    let commit = run(
        &tool,
        r#"{"action":"commit","message":"d1 roundtrip commit"}"#,
    )
    .await
    .expect("commit must succeed");
    assert!(
        commit.contains("Last commit:"),
        "commit output must append the oneline, got: {commit}"
    );
    assert!(
        commit.contains("d1 roundtrip commit"),
        "oneline must contain the subject, got: {commit}"
    );

    // 提交后 status 干净（无 M/A 条目，只剩 branch 头）。
    let status = run(&tool, r#"{"action":"status"}"#).await.unwrap();
    assert!(
        !status.contains('\t') && !status.contains(" M "),
        "worktree must be clean after commit, got: {status}"
    );
}

#[tokio::test]
async fn commit_without_changes_is_an_honest_error() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    let err = run(&tool, r#"{"action":"commit","message":"nothing"}"#)
        .await
        .expect_err("commit on empty repo must error");
    assert!(err.contains("git commit failed"), "got: {err}");
}

// --- branch_create/checkout 往返 ---------------------------------------------

#[tokio::test]
async fn branch_create_and_checkout_roundtrip() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "f.txt", "x\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"base"}"#)
        .await
        .unwrap();

    let created = run(&tool, r#"{"action":"branch_create","name":"feature/d1"}"#)
        .await
        .expect("branch_create must succeed");
    let _ = created;

    run(&tool, r#"{"action":"checkout","ref":"feature/d1"}"#)
        .await
        .expect("checkout must succeed");

    // branch -vv 输出应显示 * feature/d1。
    let branch = run(&tool, r#"{"action":"branch"}"#).await.unwrap();
    assert!(
        branch.contains("* feature/d1"),
        "checked-out branch must be starred, got: {branch}"
    );
}

// --- restore 往返 ------------------------------------------------------------

#[tokio::test]
async fn restore_discards_working_changes() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "f.txt", "original\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"base"}"#)
        .await
        .unwrap();

    // 修改 → restore → 内容回滚到已提交状态。
    write_file(tmp.path(), "f.txt", "changed but not committed\n");
    let restored = run(&tool, r#"{"action":"restore","paths":"f.txt"}"#)
        .await
        .expect("restore must succeed");
    let _ = restored;
    let content = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert_eq!(
        content, "original\n",
        "restore must discard working changes"
    );

    let status = run(&tool, r#"{"action":"status"}"#).await.unwrap();
    assert!(
        !status.contains(" M "),
        "worktree must be clean after restore, got: {status}"
    );
}

// --- stash 往返 --------------------------------------------------------------

#[tokio::test]
async fn stash_push_pop_roundtrip() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "f.txt", "base\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"base"}"#)
        .await
        .unwrap();

    // 空 stash：list 走 no-changes 臂。
    let empty = run(&tool, r#"{"action":"stash"}"#).await.unwrap();
    assert!(
        empty.contains("(no changes / empty)"),
        "empty stash list must hit the no-changes arm, got: {empty}"
    );

    // 修改 → stash push → 工作区干净。
    write_file(tmp.path(), "f.txt", "wip change\n");
    run(&tool, r#"{"action":"stash","args":"push","message":"wip"}"#)
        .await
        .expect("stash push must succeed");
    let status = run(&tool, r#"{"action":"status"}"#).await.unwrap();
    assert!(
        !status.contains(" M "),
        "worktree must be clean after stash push, got: {status}"
    );

    // list 显示条目；pop 恢复修改。
    let list = run(&tool, r#"{"action":"stash","args":"list"}"#)
        .await
        .unwrap();
    assert!(
        list.contains("wip"),
        "stash list must contain the message, got: {list}"
    );

    run(&tool, r#"{"action":"stash","args":"pop"}"#)
        .await
        .expect("stash pop must succeed");
    let content = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert_eq!(
        content, "wip change\n",
        "pop must restore the working change"
    );
}

// --- （审计修复）：读操作选项封死 --------------------------------
//
// 读原语此前接受 free-form 选项：`git diff --output=<path>` 可写任意文件、
// `--ext-diff` 可让 git 执行外部 diff 程序——读工具实为写/执行原语。
// 规则：`--` 长选项与短选项一律拒绝，唯一例外 `-<N>` 纯数字（log 条数，
// schema 文档化用法）。

#[tokio::test]
async fn read_actions_reject_long_options() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // 注入面实例：--output 写任意文件 / --ext-diff 执行外部程序 / --no-index。
    for (action, opts) in [
        ("diff", "--output=/tmp/pwned.txt"),
        ("diff", "--ext-diff"),
        ("log", "--no-index"),
        ("show", "--output=pwned.txt"),
    ] {
        let err = run(
            &tool,
            &format!(r#"{{"action":"{action}","args":"{opts}"}}"#),
        )
        .await
        .expect_err("long options must be rejected on read actions");
        assert!(
            err.contains("does not accept option"),
            "{action} {opts} must hit the option rejection, got: {err}"
        );
    }
}

#[tokio::test]
async fn read_actions_reject_short_options() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    for opts in ["-u", "-w", "-a", "-"] {
        let err = run(&tool, &format!(r#"{{"action":"diff","args":"{opts}"}}"#))
            .await
            .expect_err("short options must be rejected on read actions");
        assert!(
            err.contains("does not accept option"),
            "short option {opts} must be rejected, got: {err}"
        );
    }
}

#[tokio::test]
async fn read_actions_allow_numeric_count_and_plain_paths() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "f.txt", "hello\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // schema 文档化的 `-<N>` 数字形态（log 条数）放行。
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"c1"}"#)
        .await
        .unwrap();
    let log = run(&tool, r#"{"action":"log","args":"-5"}"#)
        .await
        .expect("-<N> numeric count must be allowed");
    assert!(log.contains("c1"), "log -5 must return commits, got: {log}");

    // 纯文件路径（schema 文档化的主用法）放行。
    let diff = run(&tool, r#"{"action":"diff","args":"f.txt"}"#)
        .await
        .expect("plain path must be allowed");
    assert!(
        !diff.contains("does not accept"),
        "plain path must pass through, got: {diff}"
    );
}

// --- NB-52 取证摩擦修复：`--` 分隔符（纯语法 token）放行 ----------------------
//
// `--` 是 git「选项区结束/路径区开始」标准分隔符，不携带执行语义；与
// `--output`/`--ext-diff`（真写/执行原语）同槽一刀切是守卫误伤——评审员
// 标准备证写法 `git diff -- <path>` 被拒。修后：`--` 放行，且其后所有
// token git 只按路径解析（零选项语义），`-` 开头的怪文件名也照常通过；
// `--` **之前**的带语义选项照旧拒绝。
#[tokio::test]
async fn read_actions_allow_double_dash_path_separator() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "f.txt", "hello\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"c1"}"#)
        .await
        .unwrap();

    // 标准备证写法 `diff -- <path>` 放行。
    let diff = run(&tool, r#"{"action":"diff","args":"-- f.txt"}"#)
        .await
        .expect("standard `-- <path>` form must be allowed");
    assert!(
        !diff.contains("does not accept"),
        "`-- f.txt` must pass through, got: {diff}"
    );

    // `--` 之后 `-` 开头 token 是路径（git 只按路径解析）——放行。
    let log = run(&tool, r#"{"action":"log","args":"-- -weird-name"}"#)
        .await
        .expect("tokens after `--` are paths, not options");
    assert!(
        !log.contains("does not accept"),
        "post-`--` tokens must bypass option guard, got: {log}"
    );

    // `--` **之前**的带语义选项照旧拒绝（`--` 不构成走私通道）。
    let err = run(&tool, r#"{"action":"diff","args":"--output=x -- f.txt"}"#)
        .await
        .expect_err("option before `--` must still be rejected");
    assert!(
        err.contains("does not accept option"),
        "pre-`--` option must be rejected, got: {err}"
    );
}

// --- BUG-20261124-009：写动作专用参数值的选项走私封死 -------------------------
//
// enum 白名单 + 专用键只挡 free-form `args`；**值本身**仍可走私 git 选项：
// `restore` paths = "--source=HEAD~1 --staged --worktree ." ≈ reset --hard
// 等价回滚（恰是刻意不暴露的破坏面）、`checkout` ref = "--force" 丢弃
// 工作区改动、`add` paths = "-f" 强加 ignored 文件、`branch_create`
// name = "-D" 形态。规则：写动作专用参数值以 '-' 开头一律诚实拒绝，
// 唯一豁免 = schema 文档化的 `-A`（stage-everything）。

#[tokio::test]
async fn write_actions_reject_option_values_in_dedicated_params() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "f.txt", "base\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"base"}"#)
        .await
        .unwrap();

    // 注入面实例：restore 组合 ≈ reset --hard / checkout --force 丢工作区 /
    // add -f 强加 ignored / branch -D 形态 / 单个 --staged。
    for (action, key, val, needle) in [
        (
            "restore",
            "paths",
            "--source=HEAD~1 --staged --worktree .",
            "looks like an option",
        ),
        ("restore", "paths", "--staged f.txt", "looks like an option"),
        ("checkout", "ref", "--force", "looks like an option"),
        ("checkout", "ref", "-f", "looks like an option"),
        ("add", "paths", "-f secret.ignored", "looks like an option"),
        ("branch_create", "name", "-D", "looks like an option"),
    ] {
        let err = run(
            &tool,
            &format!(r#"{{"action":"{action}","{key}":"{val}"}}"#),
        )
        .await
        .expect_err("option values in dedicated params must be rejected");
        assert!(
            err.contains(needle),
            "{action} {key}={val} must hit the option-value rejection, got: {err}"
        );
    }

    // 关键破坏面效果断言：被拒的 restore --source 组合不得真回滚文件。
    write_file(tmp.path(), "f.txt", "uncommitted work\n");
    let err = run(
        &tool,
        r#"{"action":"restore","paths":"--source=HEAD --staged --worktree f.txt"}"#,
    )
    .await
    .expect_err("reset-hard-equivalent smuggling must be rejected");
    assert!(err.contains("looks like an option"), "got: {err}");
    let content = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert_eq!(
        content, "uncommitted work\n",
        "rejected smuggling must not touch the worktree"
    );
}

#[tokio::test]
async fn write_actions_allow_minus_a_staging_form() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    write_file(tmp.path(), "a.txt", "a\n");
    write_file(tmp.path(), "b.txt", "b\n");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // schema 文档化的 `-A`（stage-everything）放行且真实生效。
    run(&tool, r#"{"action":"add","paths":"-A"}"#)
        .await
        .expect("documented -A staging form must be allowed");
    let status = run(&tool, r#"{"action":"status"}"#).await.unwrap();
    assert!(
        status.contains("a.txt") && status.contains("b.txt"),
        "-A must stage both files, got: {status}"
    );
}

// --- BUG-20261123-004：失败文本走 stdout 的命令被三态当成功上报 ------------
// 阳性对照实证：`git stash pop` 冲突 = CONFLICT 行+状态打 stdout、stderr 空、
// exit 1。旧三态「stdout 非空即 Ok」把冲突当成功；修后 success 旗标优先，
// stderr 空 → stdout 兜底 detail，Err 语义对齐 commit 专用路径。

#[tokio::test]
async fn stash_pop_conflict_is_honest_err() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    write_file(tmp.path(), "f.txt", "base\n");
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"base"}"#)
        .await
        .unwrap();

    // 本地修改 → stash → 上游推进同一文件 → pop 必冲突
    write_file(tmp.path(), "f.txt", "mine\n");
    run(&tool, r#"{"action":"stash","args":"push"}"#)
        .await
        .expect("stash push must succeed");
    write_file(tmp.path(), "f.txt", "theirs\n");
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"upstream"}"#)
        .await
        .unwrap();

    let err = run(&tool, r#"{"action":"stash","args":"pop"}"#)
        .await
        .expect_err("conflict pop must be an honest Err, not a false-success Ok");
    assert!(
        err.contains("git stash failed"),
        "conflict must map to Err with the shared failure prefix, got: {err}"
    );
    assert!(
        err.contains("CONFLICT"),
        "stdout-borne conflict detail must be surfaced in the Err, got: {err}"
    );
}

#[tokio::test]
async fn stash_roundtrip_and_no_stash_err_unregressed() {
    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // 干净路径不回归：push → pop 正常往返（stdout 非空 + success → Ok）
    write_file(tmp.path(), "f.txt", "work\n");
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"c1"}"#)
        .await
        .unwrap();
    write_file(tmp.path(), "f.txt", "wip\n");
    let pushed = run(&tool, r#"{"action":"stash","args":"push"}"#)
        .await
        .expect("stash push must succeed");
    assert!(!pushed.contains("failed"), "got: {pushed}");
    let popped = run(&tool, r#"{"action":"stash","args":"pop"}"#)
        .await
        .expect("clean stash pop must stay Ok");
    assert!(
        popped.contains("f.txt") || !popped.contains("failed"),
        "got: {popped}"
    );
    let restored = std::fs::read_to_string(tmp.path().join("f.txt")).unwrap();
    assert_eq!(restored, "wip\n", "pop must restore stashed content");

    // 空 stash 报错不回归：stdout 空 + stderr "No stash entries found" → Err
    let err = run(&tool, r#"{"action":"stash","args":"pop"}"#)
        .await
        .expect_err("pop with empty stash must stay an Err");
    assert!(
        err.contains("git stash failed") && err.contains("No stash entries"),
        "got: {err}"
    );
}

// --- 2026-12-18 git 安全面收尾：读动作不执行仓库配置的外部程序 ----------------
//
// git 工具声明 FileRead（LOW，免审批），而仓库本地 `.git/config` + 入库的
// `.gitattributes` 能让「读 diff/status」执行仓库指定命令（模型经 write_file
// 可直写这两处，绕过 `git config` 旗标扫描）：
// - `diff.external`（porcelain 默认允许外部 diff）；
// - `diff.<drv>.textconv` + `.gitattributes` 的 `diff=<drv>`（默认开启）；
// - `core.fsmonitor` = hook 路径（`status` 刷新 index 时执行）。
// 封堵：diff/show 构造期带 `--no-ext-diff --no-textconv`（`args` 侧选项全
// 拒，调用方覆盖不了），全部动作入口前置 `-c core.fsmonitor=false`。
// 阳性对照：同一夹具下裸 `git`（无加固旗标）三个标记全部出现——夹具确实
// 上膛，不是「本来就不会执行」的假绿。

/// Linux git 只点火/执行有 exec 位的 hook 与外部程序（Windows git 不要求，
/// 设位无害）——夹具落盘后统一补 0o755，缺位时阳性对照假红（基线 commit
/// 反而成功）。
#[cfg(unix)]
fn ensure_exec_bit(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// 写一个「只落标记」的 sh 脚本（git 外部程序/hook 的跨平台可执行形态），
/// 返回 git 配置可用的路径（正斜杠）。
fn marker_script(dir: &std::path::Path, name: &str) -> String {
    let marker = dir.join(format!("{name}.ran"));
    let marker_path = marker.to_string_lossy().replace('\\', "/");
    let script = dir.join(name);
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho ran > \"{marker_path}\"\nexit 0\n"),
    )
    .unwrap();
    #[cfg(unix)]
    ensure_exec_bit(&script);
    script.to_string_lossy().replace('\\', "/")
}

fn marker_exists(dir: &std::path::Path, name: &str) -> bool {
    dir.join(format!("{name}.ran")).exists()
}

#[tokio::test]
async fn read_actions_do_not_run_repo_configured_external_programs() {
    use std::process::Command;

    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let scripts = TempDir::new().unwrap();
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // 基线提交 + 未暂存修改（diff/show/status 都有内容可读）。
    write_file(tmp.path(), "f.txt", "line1\n");
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"base"}"#)
        .await
        .unwrap();
    write_file(tmp.path(), "f.txt", "line1\nline2\n");

    let plain_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(tmp.path())
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "plain `git {}` must succeed: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let config = |key: &str, value: &str| plain_git(&["config", key, value]);

    // 逐面武装 + 阳性对照（裸 git 下该面确实执行）。
    config("core.fsmonitor", &marker_script(scripts.path(), "fs.sh"));
    plain_git(&["status"]);
    assert!(
        marker_exists(scripts.path(), "fs.sh"),
        "fixture must be armed: plain `git status` must run the fsmonitor hook"
    );
    config(
        "diff.evil.textconv",
        &marker_script(scripts.path(), "tc.sh"),
    );
    write_file(tmp.path(), ".gitattributes", "f.txt diff=evil\n");
    plain_git(&["diff"]);
    assert!(
        marker_exists(scripts.path(), "tc.sh"),
        "fixture must be armed: plain `git diff` must run the textconv driver"
    );
    config("diff.external", &marker_script(scripts.path(), "ext.sh"));
    plain_git(&["diff"]);
    assert!(
        marker_exists(scripts.path(), "ext.sh"),
        "fixture must be armed: plain `git diff` must run the external diff"
    );
    for name in ["fs.sh", "tc.sh", "ext.sh"] {
        std::fs::remove_file(scripts.path().join(format!("{name}.ran"))).unwrap();
    }

    // 加固后的工具读动作：三个面一个都不执行，读到的内容照常。
    let status = run(&tool, r#"{"action":"status"}"#).await.unwrap();
    assert!(
        status.contains("M f.txt") && status.contains(".gitattributes"),
        "status must still report the worktree, got: {status}"
    );
    for (action, args, needle) in [
        ("diff", "", "+line2"),
        ("diff", "f.txt", "+line2"),
        ("show", "", "line1"),
        ("log", "", "base"),
    ] {
        let out = run(
            &tool,
            &format!(r#"{{"action":"{action}","args":"{args}"}}"#),
        )
        .await
        .unwrap_or_else(|e| panic!("{action} must succeed, got: {e}"));
        assert!(
            out.contains(needle),
            "{action} must still return the raw content ({needle}), got: {out}"
        );
    }

    // `args` 侧翻不掉加固旗标（`--ext-diff`/`--textconv`/`-c` 都是选项）。
    for opts in ["--ext-diff", "--textconv", "-c core.fsmonitor=x"] {
        let err = run(&tool, &format!(r#"{{"action":"diff","args":"{opts}"}}"#))
            .await
            .expect_err("hardening flags must not be overridable via args");
        assert!(
            err.contains("does not accept option"),
            "{opts} must be rejected, got: {err}"
        );
    }

    for name in ["fs.sh", "tc.sh", "ext.sh"] {
        assert!(
            !marker_exists(scripts.path(), name),
            "hardened read actions must not run the repo-configured program {name}"
        );
    }
}

// ==== S31-4（2026-12-18）：core.hooksPath 钩子面硬化 ====
//
// 仓库 .git/hooks/pre-commit 是「克隆即执行」面：模型 clone 含恶意钩子
// 的仓库后 commit，GitTool 会替它点火。硬化 = 全部动作前置
// `-c core.hooksPath=<tmp>/nemesis_disabled_hooks`（目录不创建，git
// 找不到钩子文件即静默跳过；-c 优先级高于仓库 config 无从反制）。
// 阳性对照：同一夹具下裸 `git commit` 确实跑钩子（标记落盘）——夹具
// 确实上膛，不是「本来就不会执行」的假绿。突变对照：摘掉硬化旗标后
// 钩子 exit 1 会直接卡死 commit——本测试必红。
#[tokio::test]
async fn write_actions_do_not_run_repo_pre_commit_hook() {
    use std::process::Command;

    let tmp = TempDir::new().unwrap();
    assert!(init_repo(tmp.path()), "git must be available");
    let scripts = TempDir::new().unwrap();
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());

    // 标准 hooks 目录种 pre-commit（落标记 + exit 1：若被点火，commit
    // 直接失败——双重断言面）。
    let marker = scripts.path().join("hook.ran");
    let marker_path = marker.to_string_lossy().replace('\\', "/");
    let hook = tmp.path().join(".git").join("hooks");
    std::fs::create_dir_all(&hook).unwrap();
    std::fs::write(
        hook.join("pre-commit"),
        format!("#!/bin/sh\necho ran > \"{marker_path}\"\nexit 1\n"),
    )
    .unwrap();
    // Linux git 只点火有 exec 位的 hook（Windows git 不要求，无条件设
    // 0o755 在 Windows 是 no-op）——缺位时基线 commit 反而成功，阳性
    // 对照假红。
    #[cfg(unix)]
    ensure_exec_bit(&hook.join("pre-commit"));

    // 阳性对照：裸 git commit 确实点火（标记出现 + commit 被钩子拦）。
    let plain = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(tmp.path())
            .output()
            .expect("spawn git");
        (
            out.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    std::fs::write(tmp.path().join("f.txt"), "line1\n").unwrap();
    let (ok, _) = plain(&["add", "-A"]);
    assert!(ok, "plain git add must succeed");
    let (ok, out) = plain(&["commit", "-m", "base"]);
    assert!(
        !ok,
        "fixture must be armed: hook exit 1 must block plain commit: {out}"
    );
    assert!(
        marker.exists(),
        "fixture must be armed: plain `git commit` must run the pre-commit hook"
    );
    std::fs::remove_file(&marker).unwrap();

    // 加固后的工具写动作：钩子不点火，commit 照常成功。
    let out = run(&tool, r#"{"action":"commit","message":"hardened"}"#)
        .await
        .expect("hardened commit must succeed (hook must not fire)");
    assert!(
        !marker.exists(),
        "hardened commit must not run the repo pre-commit hook, output: {out}"
    );
    let log = run(&tool, r#"{"action":"log"}"#).await.unwrap();
    assert!(
        log.contains("hardened"),
        "commit must actually land, got: {log}"
    );

    // 仓库侧 core.hooksPath 反制无效（-c 优先级更高）：仓库 config 把
    // hooksPath 指回标准目录也翻不掉加固。
    let hooks_std = hook.to_string_lossy().replace('\\', "/");
    let (ok, _) = plain(&["config", "core.hooksPath", &hooks_std]);
    assert!(ok, "config hooksPath must succeed");
    std::fs::write(tmp.path().join("f.txt"), "line1\nline2\n").unwrap();
    run(&tool, r#"{"action":"add","paths":"f.txt"}"#)
        .await
        .unwrap();
    let out = run(&tool, r#"{"action":"commit","message":"second"}"#)
        .await
        .expect("repo hooksPath must not override the hardening flag");
    assert!(
        !marker.exists(),
        "repo-configured hooksPath must not re-arm the hook, output: {out}"
    );
}

// --- BUG-20261229-007: run_git 读侧无帽排干 → 1 MiB 丢头保尾 ---

/// 生成 n 行确定性内容（行宽 ~70 字节，counter 打底保证 v1/v2 逐行不同）。
fn big_lines(tag: &str, n: usize) -> String {
    (0..n)
        .map(|i| format!("{tag} line {i:06} xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n"))
        .collect()
}

#[tokio::test]
async fn git_read_output_capped_at_1mib_with_truncation_marker() {
    let tmp = TempDir::new().unwrap();
    if !init_repo(tmp.path()) {
        return; // git 不在测试机：skip（沿用本文件约定）
    }
    let tool = GitTool::new(tmp.path().to_string_lossy().to_string());
    // v1：20000 行 (~1.4 MiB) → add + commit。
    std::fs::write(tmp.path().join("big.txt"), big_lines("v1", 20_000)).unwrap();
    run(&tool, r#"{"action":"add","paths":"big.txt"}"#)
        .await
        .unwrap();
    run(&tool, r#"{"action":"commit","message":"v1"}"#)
        .await
        .unwrap();
    // v2：逐行全换 → diff 输出 ~2.8 MiB，必超 1 MiB 帽。
    std::fs::write(tmp.path().join("big.txt"), big_lines("v2", 20_000)).unwrap();
    let out = run(&tool, r#"{"action":"diff","args":"big.txt"}"#)
        .await
        .expect("diff must succeed");
    // 有界：结果串远小于原始 diff 量（丢头保尾后 ~1 MiB + 标记 + 头部行）。
    assert!(
        out.len() < 2 * 1024 * 1024,
        "diff output must be capped, got {} bytes",
        out.len()
    );
    // 诚实截断标记在位（丢头保尾单一真相源文案）。
    assert!(
        out.contains("[output capture capped: first"),
        "truncation marker must be present, tail: {}",
        &out[out.len().saturating_sub(300)..]
    );
    // 保尾：最后一行是 v2 内容（尾部保留语义，非头部）。
    assert!(
        out.contains("v2 line 019999"),
        "tail must be preserved (v2 tail line), tail: {}",
        &out[out.len().saturating_sub(300)..]
    );
}
