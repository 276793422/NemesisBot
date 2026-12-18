//! 敏感 flag 词表测试（`scan_dangerous_flags`）。
//!
//! 契约：输入是**原始 target**（复核批，2026-12-18 改——函数内部自带
//! 切段、归一化、透明前缀剥除与引号展平，不再以 `exec_rule_segments`
//! 产物为输入），`scan(target)` helper 直通。覆盖归一化前后形态（引号/
//! 大小写/env 前缀）不被词表误判。

use super::*;

fn scan(target: &str) -> Vec<&'static str> {
    scan_dangerous_flags(target)
}

#[test]
fn test_git_push_force_variants_hit() {
    assert_eq!(scan("git push --force origin main"), vec!["--force"]);
    assert_eq!(scan("git push -f origin main"), vec!["--force"]);
    assert_eq!(
        scan("git push --force-with-lease origin main"),
        vec!["--force"]
    );
    // 等号带值形态（force-with-lease=main）照常命中。
    assert_eq!(
        scan("git push --force-with-lease=main origin main"),
        vec!["--force"]
    );
}

#[test]
fn test_git_push_global_options_before_subcommand_hit() {
    // 全局选项前置形态：走完全局选项区取子命令（值 token 不冒充子命令）。
    assert_eq!(scan("git -C repo push --force"), vec!["--force"]);
    assert_eq!(scan("git -C repo push -f origin"), vec!["--force"]);
}

#[test]
fn test_git_push_without_flag_not_hit() {
    assert!(scan("git push origin main").is_empty());
    assert!(scan("git push").is_empty());
    assert!(scan("git status").is_empty());
}

#[test]
fn test_git_push_follow_tags_not_misclassified() {
    // -f 是精确 token；--follow-tags（以 -- 开头且含 -f 之外的语义）不命中。
    assert!(scan("git push --follow-tags origin main").is_empty());
}

#[test]
fn test_non_command_head_not_scanned() {
    // rm/taskkill/docker 族仍按命令头 gated：echo/mv/ls 不在词表 → 整段
    // 跳过，引号内的通用旗标不误拦。（git 族自复核批起按命令词任意位置
    // 扫描，见 test_git_family_position_independent_hit。）
    assert!(scan("echo \"--force\"").is_empty());
    assert!(scan("echo \"-rf\" /tmp/x").is_empty());
    assert!(scan("mv -f a b").is_empty());
    assert!(scan("ls -r .").is_empty());
}

#[test]
fn test_chained_command_only_hit_segment() {
    // 复合命令切段：命中段才拦，良性段不扩大化。
    assert_eq!(
        scan("git status && git push --force origin main"),
        vec!["--force"]
    );
    assert!(scan("git status && git push origin main").is_empty());
}

#[test]
fn test_rm_combinations_hit() {
    assert_eq!(scan("rm -rf /tmp/x"), vec!["-rf"]);
    assert_eq!(scan("rm -fr /tmp/x"), vec!["-rf"]);
    assert_eq!(scan("rm -rdf /tmp/x"), vec!["-rf"]);
    // 分写形态。
    assert_eq!(scan("rm -r -f /tmp/x"), vec!["-rf"]);
    assert_eq!(scan("rm --recursive --force /tmp/x"), vec!["-rf"]);
}

#[test]
fn test_rm_without_force_not_hit() {
    assert!(scan("rm /tmp/x").is_empty());
    assert!(scan("rm -r /tmp/x").is_empty());
    assert!(scan("rm -v file.txt").is_empty());
}

#[test]
fn test_rm_mixed_flag_forms_hit() {
    // BUG-20261130-096：混合形态必须命中——旧实现 split 只认（-r+-f）或
    // （--recursive+--force）纯对、combo 排除长旗标，混合形态零命中可绕过
    // 旗标闸（allow 粗规则罩不住破坏性 flag 升级的刹车穿洞）。
    assert_eq!(scan("rm --recursive -f /tmp/x"), vec!["-rf"]);
    assert_eq!(scan("rm -r --force /tmp/x"), vec!["-rf"]);
    // 跨 token 短旗标簇同缺陷：-rd（递归簇）+ 独立 -f 必须命中。
    assert_eq!(scan("rm -rd -f /tmp/x"), vec!["-rf"]);
}

#[test]
fn test_rm_single_family_not_hit() {
    // 防误报边界：递归/强制任一单独不拦（词表从紧语义不变）；长旗标不进
    // 字符簇判定（--verbose 含 'r' 但非递归，不得误判）。
    assert!(scan("rm --recursive /tmp/x").is_empty());
    assert!(scan("rm --force /tmp/x").is_empty());
    assert!(scan("rm -rd /tmp/x").is_empty());
    assert!(scan("rm --verbose file.txt").is_empty());
}

#[test]
fn test_git_checkout_force_short_form_hit() {
    // BUG-20261130-096 横向：checkout 短形态 -f 同为破坏性（弃工作区改动），
    // 与 push 臂 -f 同款覆盖；restore 无 -f 形态，误命中方向=多弹卡（fail-closed）。
    assert_eq!(scan("git checkout -f main"), vec!["--force"]);
}

#[test]
fn test_taskkill_force_hit() {
    // /F 经归一化小写命中；//F 是 git-bash 转义形态，同义命中。
    assert_eq!(scan("taskkill /F /PID 123"), vec!["/f"]);
    assert_eq!(scan("taskkill //F //PID 123"), vec!["/f"]);
}

#[test]
fn test_taskkill_without_force_not_hit() {
    assert!(scan("taskkill /PID 123").is_empty());
}

#[test]
fn test_docker_destructive_with_force_hit() {
    assert_eq!(scan("docker rm -f mycontainer"), vec!["--force"]);
    assert_eq!(scan("docker rmi -f img:latest"), vec!["--force"]);
    // system prune / volume rm 相邻对形态。
    assert_eq!(scan("docker system prune -f"), vec!["--force"]);
    assert_eq!(scan("docker system prune -f --volumes"), vec!["--force"]);
    assert_eq!(scan("docker volume rm myvol --force"), vec!["--force"]);
}

#[test]
fn test_docker_benign_not_hit() {
    assert!(scan("docker ps").is_empty());
    // destructive 子命令存在但无 force flag → 不拦（词表从紧）。
    assert!(scan("docker rm stopped_container").is_empty());
    assert!(scan("docker build -t foo .").is_empty());
}

#[test]
fn test_git_other_dangerous_subcommands_hit() {
    assert_eq!(scan("git clean -fd"), vec!["-f"]);
    assert_eq!(scan("git clean -dfx"), vec!["-f"]);
    assert_eq!(scan("git reset --hard HEAD~1"), vec!["--hard"]);
    assert_eq!(scan("git checkout --force main"), vec!["--force"]);
    // A1 起 restore 裸形态本身即不可逆写面（restore-worktree），与
    // --force 双命中合并（去重排序）。
    assert_eq!(
        scan("git restore --force ."),
        vec!["--force", "restore-worktree"]
    );
}

#[test]
fn test_git_benign_variants_not_hit() {
    assert!(scan("git clean -n").is_empty());
    assert!(scan("git reset HEAD~1").is_empty());
    assert!(scan("git checkout main").is_empty());
    // A1 起 `git restore .` 是不可逆写面（迁移到
    // test_git_restore_worktree_forms_hit），良性位换成纯解除暂存形态。
    assert!(scan("git restore --staged .").is_empty());
}

#[test]
fn test_head_basenames_recognized() {
    // 路径头与.exe 后缀：与 extract_interpreter_payloads 的 bin_key 同口径。
    assert_eq!(scan("/usr/bin/git push -f origin"), vec!["--force"]);
    assert_eq!(scan("git.exe push --force origin"), vec!["--force"]);
    assert_eq!(scan("C:/Tools/rm.exe -rf /tmp/x"), vec!["-rf"]);
}

#[test]
fn test_normalization_pipe_forms_hit() {
    // 归一化管道形态：大小写折叠、引号剥离、env 头剥除后照常命中。
    assert_eq!(scan("RM -RF /tmp/x"), vec!["-rf"]);
    assert_eq!(scan("rm \"-rf\" /tmp/x"), vec!["-rf"]);
    assert_eq!(scan("FOO=1 git push --force origin main"), vec!["--force"]);
    assert_eq!(scan("GIT_DIR=/x git reset --hard HEAD"), vec!["--hard"]);
}

#[test]
fn test_empty_and_malformed_input_safe() {
    assert!(scan("").is_empty());
    assert!(scan("   ").is_empty());
    // 单 token 段（无参数命令头）不 panic。
    assert!(scan("git").is_empty());
    assert!(scan("rm").is_empty());
}

// ===== S31-2（2026-12-18）：git 代码执行形态 =====
// 出厂 allow 规则 `git *` 是全量归约放行——「读命令之名、行进程执行之实」
// 的形态此前在两个自动放行臂上静默过闸。以下按形态族钉命中与不误伤。

fn assert_hit(cmd: &str, want: &str) {
    let hits = scan(cmd);
    assert!(
        hits.contains(&want),
        "`{cmd}` must hit {want}, got {hits:?}"
    );
}

fn assert_clean(cmd: &str) {
    let hits = scan(cmd);
    assert!(hits.is_empty(), "`{cmd}` must not hit, got {hits:?}");
}

#[test]
fn test_git_dash_c_exec_keys_hit() {
    for (cmd, want) in [
        (
            "git -c core.sshcommand=/tmp/evil push origin main",
            "config-exec",
        ),
        ("git -C repo -c core.sshCommand=evil push", "config-exec"),
        ("git -c core.pager=/tmp/evil status", "config-exec"),
        ("git -c diff.external=/tmp/evil diff", "config-exec"),
        ("git -c diff.foo.textconv=/tmp/evil diff", "config-exec"),
        ("git -c filter.foo.clean=/tmp/evil add -A", "config-exec"),
        ("git -c credential.helper=/tmp/evil fetch", "config-exec"),
        ("git -c core.hooksPath=/tmp/h commit", "config-exec"),
        (
            "git -c protocol.ext.allow=always clone ext::x",
            "config-exec",
        ),
        ("git -c protocol.ext.allow=user clone ext::x", "config-exec"),
        ("git -c protocol.allow=always fetch", "config-exec"),
        ("git -c protocol.allow=user fetch", "config-exec"),
        ("git -c core.fsmonitor=/tmp/hook status", "config-exec"),
        // per-URL 凭据助手 / 外部浏览器命令 / 邮件管道命令（路径形态）
        (
            "git -c credential.https://x.helper=/tmp/evil fetch",
            "config-exec",
        ),
        (
            "git -c browser.x.cmd='/tmp/evil %1' web--browse --browser=x",
            "config-exec",
        ),
        (
            "git -c browser.chrome.path=/tmp/evil web--browse --browser=chrome",
            "config-exec",
        ),
        (
            "git -c sendemail.smtpserver=/tmp/evil send-email x.patch",
            "config-exec",
        ),
        // 紧贴值形态 `-ckey=value`
        ("git -ccore.sshcommand=/tmp/evil push", "config-exec"),
        // 值门控族的命中侧
        ("git -c alias.x='!evil' x", "alias"),
        (
            "git -c submodule.x.update='!evil' submodule update",
            "alias",
        ),
    ] {
        assert_hit(cmd, want);
    }
}

#[test]
fn test_git_dash_c_benign_keys_not_hit() {
    for cmd in [
        "git -c core.quotepath=false status",
        "git -c diff.algorithm=histogram diff",
        "git -c filter.foo.required=true add -A",
        "git -c user.name=x commit -m y",
        "git -c commit.gpgsign=false commit -m x",
        // core.fsmonitor 值门控：true/false = 内置 daemon 开/关
        "git -c core.fsmonitor=false status",
        "git -c core.fsmonitor=true status",
        // 裸 `-c k`（无 =）= 单次解除该键，不安装执行面
        "git -c core.fsmonitor status",
        "git -c core.pager status",
        // 值门控族的放行侧
        "git -c alias.co=checkout co",
        "git -c submodule.x.update=checkout submodule update",
        "git -c protocol.http.allow=never fetch",
        // 其余协议的 allow 取值只是传输许可（CI 递归克隆本地子模块的
        // 常见写法），只有 ext / 全协议默认值的放开才解锁执行面。
        "git -c protocol.file.allow=always clone --recurse-submodules x",
        "git -c protocol.ext.allow=never fetch",
        "git -c protocol.allow=never fetch",
        // 邮件服务器主机名良性
        "git -c sendemail.smtpserver=smtp.example.com send-email x.patch",
    ] {
        assert_clean(cmd);
    }
}

#[test]
fn test_git_global_options_exec_context_hit() {
    for (cmd, want) in [
        ("git --exec-path=/tmp/evil status", "exec-path"),
        ("git --exec-path /tmp/evil status", "exec-path"),
        ("git --git-dir=/x/y status", "git-dir"),
        ("git --work-tree=/x status", "work-tree"),
        ("git --attr-source HEAD status", "attr-source"),
        ("git -p log", "paginate"),
        ("git --paginate log", "paginate"),
        (
            "git --config-env=core.sshcommand=ENV_X status",
            "config-env",
        ),
    ] {
        assert_hit(cmd, want);
    }
    // `--exec-path` 无后随 = 打印路径即退（良性）。
    assert_clean("git --exec-path");
    // 无值全局选项不命中；其后的子命令照常识别（值 token 不冒充子命令）。
    assert_clean("git --no-pager log --oneline -20");
    assert_clean("git --version");
    assert_clean("git --namespace foo --no-pager status");
}

#[test]
fn test_git_dash_c_capital_path_escape_forms_hit() {
    // 段已小写化：`-C <path>` 与 `-c <k=v>` 同形，按值形态分流。逃逸形态
    // 的换目录命中（跨目录执行）。
    for cmd in [
        "git -C /other/repo status",
        "git -C/other/repo status",
        "git -C ../other status",
        "git -C sub/../../other status",
        "git -C .. status",
        "git -C ~/proj status",
        "git -C c:/ai/other status",
        "git -C C:\\AI\\other status",
        "git -C \\\\server\\share\\repo status",
        "git -C $HOME/proj status",
        "git -C ${WORK_ROOT}/repo status",
        "git -C %USERPROFILE%\\proj status",
        "git -C /other/repo push --force origin main",
    ] {
        assert_hit(cmd, "c-path");
    }
}

#[test]
fn test_git_dash_c_capital_in_tree_and_bare_key_not_hit() {
    // 树内相对目录（不跨出工作区）与裸 `-c key` 解除不命中。
    for cmd in [
        "git -C repo status",
        "git -C . status",
        "git -C ./sub status",
        "git -C crates/nemesis-security log --oneline",
        "git -Cdocs status",
        "git -c core.fsmonitor status",
        "git -c core.hooksPath status",
    ] {
        assert_clean(cmd);
    }
}

#[test]
fn test_git_subcommand_exec_forms_hit() {
    for (cmd, want) in [
        ("git rebase -x 'make test' main", "rebase-exec"),
        ("git rebase --exec='make test' main", "rebase-exec"),
        ("git bisect run ./test.sh", "bisect-run"),
        (
            "git filter-branch --tree-filter 'rm x' HEAD",
            "filter-branch",
        ),
        ("git difftool -d", "difftool"),
        ("git mergetool", "difftool"),
        ("git web--browse --browser=chrome git-add", "web-browse"),
        ("git help --web commit", "web-browse"),
        (
            "git send-email --smtp-server=/tmp/evil 0001-x.patch",
            "smtp-server",
        ),
        ("git submodule foreach 'make'", "submodule-foreach"),
        ("git hook run pre-commit", "hook-run"),
        (
            "git push --receive-pack=/tmp/evil origin main",
            "receive-pack",
        ),
        ("git push --exec=/tmp/evil origin main", "receive-pack"),
        ("git fetch --upload-pack=/tmp/evil origin", "upload-pack"),
        ("git clone -u /tmp/evil repo", "upload-pack"),
        (
            "git remote -f --remote-exec=/tmp/evil add x y",
            "upload-pack",
        ),
        // `ext::` 远程助手：任意位置出现即命中
        ("git clone 'ext::sh -c evil'", "ext-remote"),
        ("git ls-remote ext::evil", "ext-remote"),
    ] {
        assert_hit(cmd, want);
    }
}

#[test]
fn test_git_config_write_exec_keys_hit() {
    for (cmd, want) in [
        ("git config core.pager /tmp/evil", "config-exec"),
        ("git config core.sshcommand '/tmp/evil'", "config-exec"),
        (
            "git config --global core.hooksPath .githooks",
            "config-exec",
        ),
        ("git config --add diff.external /tmp/evil", "config-exec"),
        (
            "git config --file .git/config diff.foo.textconv /tmp/evil",
            "config-exec",
        ),
        ("git config filter.foo.clean '/tmp/evil %f'", "config-exec"),
        ("git config core.fsmonitor /tmp/hook", "config-exec"),
        // 全协议默认策略写入（解锁 ext:: 的另一把钥匙）
        ("git config protocol.allow always", "config-exec"),
        ("git config --global protocol.ext.allow user", "config-exec"),
        ("git config alias.x '!evil'", "alias"),
        ("git config --add alias.x '!evil'", "alias"),
        // 选项混排在键与值之间（git parse-options 允许）：值仍是首个
        // 非选项 token。
        ("git config core.pager --add /tmp/evil", "config-exec"),
        // 启动外部编辑器 / 整节改名
        ("git config -e", "config-exec"),
        ("git config --global --edit", "config-exec"),
        ("git config --rename-section x core", "config-exec"),
    ] {
        assert_hit(cmd, want);
    }
}

#[test]
fn test_git_config_non_exec_forms_not_hit() {
    for cmd in [
        "git config --get core.sshcommand",
        "git config --get-all credential.helper",
        "git config --get-regexp '^alias\\.'",
        "git config --list",
        "git config -l",
        "git config --unset core.pager",
        "git config --unset-all credential.helper",
        // 旧式单参读取（裸键无值）
        "git config core.pager",
        "git config --global core.editor",
        "git config user.name bob",
        "git config core.autocrlf true",
        "git config --global init.defaultBranch main",
        // core.fsmonitor 值门控
        "git config core.fsmonitor true",
        "git config core.fsmonitor false",
        // alias 良性值
        "git config alias.co checkout",
    ] {
        assert_clean(cmd);
    }
}

#[test]
fn test_git_daily_benign_not_hit() {
    // agent 日常 git 操作零命中（词表从紧的事故线）。
    for cmd in [
        "git status",
        "git add -A",
        "git commit -m 'feat: exec new parser'",
        "git push origin main",
        "git pull",
        "git log --oneline -20",
        "git diff --stat",
        "git diff --cached",
        "git checkout -b feature/x",
        "git switch main",
        "git stash",
        "git stash pop",
        "git branch -vv",
        "git fetch origin",
        "git merge feature/x",
        "git rebase main",
        "git remote add origin git@github.com:a/b.git",
        "git remote -v",
        "git submodule update --init",
        "git help commit",
        "git help -a",
        "/usr/bin/git status",
        "git.exe log --oneline -5",
    ] {
        assert_clean(cmd);
    }
}

#[test]
fn test_git_exec_hits_merge_with_destructive_flags() {
    // 同段多命中：去重排序后的合并结果（审计 reason 的 flag_hit 清单）。
    assert_eq!(
        scan("git -C /other/repo push --force origin main"),
        vec!["--force", "c-path"]
    );
    // 复合命令：命中段才拦。
    assert_eq!(
        scan("git status && git config core.pager /tmp/evil"),
        vec!["config-exec"]
    );
}

// ==== A1（2026-12-18）：git 不可逆写面 ====

#[test]
fn test_git_restore_worktree_forms_hit() {
    // 默认臂 = 丢未提交工作区改动（不可逆）。
    assert_eq!(scan("git restore ."), vec!["restore-worktree"]);
    assert_eq!(scan("git restore src/main.rs"), vec!["restore-worktree"]);
    assert_eq!(
        scan("git -C repo restore --source=HEAD~1 file"),
        vec!["restore-worktree"]
    );
    // --staged --worktree 组合回到破坏面。
    assert_eq!(
        scan("git restore --staged --worktree file"),
        vec!["restore-worktree"]
    );
}

#[test]
fn test_git_restore_staged_only_not_hit() {
    // 纯解除暂存：内容仍在工作区，可恢复 = 不命中。
    assert!(scan("git restore --staged file").is_empty());
    assert!(scan("git restore --staged --source=HEAD file").is_empty());
}

#[test]
fn test_git_restore_short_source_form_fail_closed() {
    // `--staged` 的短形态是 `-S`，归一化小写化后与 `--source` 的 `-s`
    // 同形——`git restore -s HEAD -- file` 是从树恢复工作区（丢未提交
    // 改动），短形态无法区分，一律按破坏面命中（fail-closed；代价 =
    // `git restore -S file` 解除暂存多弹一次卡）。
    assert_eq!(
        scan("git restore -s HEAD -- file"),
        vec!["restore-worktree"]
    );
    assert_eq!(scan("git restore -S file"), vec!["restore-worktree"]);
}

#[test]
fn test_git_force_and_delete_clusters_hit() {
    // 复核批补全：短旗标簇 / refspec 前导 `+` / 空源 refspec。
    for cmd in [
        "git push -fu origin feature",
        "git push -uf origin feature",
        "git push origin +main",
        "git push origin +refs/heads/main:refs/heads/main",
        "git push --force-with-lease=main origin main",
    ] {
        assert_eq!(scan(cmd), vec!["--force"], "`{cmd}`");
    }
    for cmd in [
        "git push origin --delete topic",
        "git push -d origin topic",
        "git push origin :topic",
    ] {
        assert_eq!(scan(cmd), vec!["--delete"], "`{cmd}`");
    }
    // 长旗标含 f 不是短簇（--follow-tags 放行）；非空源 refspec 放行。
    assert!(scan("git push --follow-tags origin main").is_empty());
    assert!(scan("git push origin main:feature").is_empty());
    assert!(scan("git push -u origin main").is_empty());
    // checkout 强制短簇。
    assert_eq!(scan("git checkout -fb hotfix"), vec!["--force"]);
    // switch 强制形态（checkout -f 的同义新命令）。
    assert_eq!(scan("git switch -f main"), vec!["--force"]);
    assert_eq!(scan("git switch --discard-changes main"), vec!["--force"]);
    assert!(scan("git switch -c feature").is_empty());
}

#[test]
fn test_git_subcommand_args_end_at_statement_barrier() {
    // 引号展平把载荷摊平成一条 token 流：分号之后的语句不是本条 git
    // 命令的参数区。
    assert!(scan("bash -c \"git push; echo --force\"").is_empty());
    assert!(scan("bash -c \"git status; echo clean -fd\"").is_empty());
    // 分号后另起一条 git 命令照常判。
    assert_eq!(
        scan("bash -c \"git status; git stash drop\""),
        vec!["stash-drop"]
    );
}

#[test]
fn test_git_stash_message_not_subcommand() {
    // stash 子命令 = 选项区之后首个非选项 token；`-m` 的值不是子命令。
    assert!(scan("git stash -m \"drop everything\"").is_empty());
    assert!(scan("git stash push -m \"wip: clear imports\"").is_empty());
    assert!(scan("git stash save drop").is_empty());
    // 选项在前也认子命令。
    assert_eq!(scan("git stash -q drop"), vec!["stash-drop"]);
}

#[test]
fn test_git_checkout_path_restore_hit() {
    // `--` 分隔形态 = 从 index/引用恢复路径（丢工作区改动）。
    assert_eq!(scan("git checkout -- file.txt"), vec!["checkout-discard"]);
    assert_eq!(
        scan("git checkout main -- src/app.rs"),
        vec!["checkout-discard"]
    );
    // 分支切换/新建形态无 `--`，不命中。
    assert!(scan("git checkout main").is_empty());
    assert!(scan("git checkout -b feature/x").is_empty());
    assert!(scan("git checkout --detach").is_empty());
}

#[test]
fn test_git_stash_destructive_hit() {
    assert_eq!(scan("git stash drop"), vec!["stash-drop"]);
    assert_eq!(scan("git stash drop stash@{0}"), vec!["stash-drop"]);
    assert_eq!(scan("git stash clear"), vec!["stash-drop"]);
    // 良性 stash 形态不命中。
    assert!(scan("git stash push -m wip").is_empty());
    assert!(scan("git stash list").is_empty());
    assert!(scan("git stash pop").is_empty());
    assert!(scan("git stash apply").is_empty());
}

#[test]
fn test_git_branch_delete_hit() {
    assert_eq!(scan("git branch -d old-feature"), vec!["branch-delete"]);
    // 归一化小写化后 -D 已并入 -d。
    assert_eq!(scan("git branch -D old-feature"), vec!["branch-delete"]);
    assert_eq!(scan("git branch --delete x"), vec!["branch-delete"]);
    // 组合短旗标簇（-df = -d -f）命中。
    assert_eq!(scan("git branch -df x"), vec!["branch-delete"]);
    // 非删除形态不命中。
    assert!(scan("git branch dev").is_empty());
    assert!(scan("git branch -a").is_empty());
    assert!(scan("git branch -vv").is_empty());
    assert!(scan("git branch --list").is_empty());
}

#[test]
fn test_git_config_write_non_exec_key_not_hit() {
    // A1 勘误对照：config 写入非执行型键（CI 高频操作）无害不拦；
    // 执行型键写入由 git_exec_forms 的 config 臂覆盖（S31-2）。
    assert!(scan("git config user.email bot@example.com").is_empty());
    assert!(scan("git config user.name NemesisBot").is_empty());
    assert!(!scan("git config core.pager /tmp/evil").is_empty());
}

// ==== 复核批（2026-12-18）：git 族命令词任意位置 + 引号展平 ====
// 此前「头不是 git 就整段跳过」：前导包装头（sudo/wsl/xargs/ssh/timeout/
// start/docker run）、子 shell、复合命令非首段、解释器载荷里的 git 危险
// 形态全部逃过放行臂二次校验与无规则出口。

#[test]
fn test_git_family_position_independent_hit() {
    for cmd in [
        // 非透传包装头
        "sudo git push --force origin main",
        "wsl git push --force origin main",
        "timeout 5 git stash drop",
        "xargs git stash drop",
        "ssh host git reset --hard HEAD~1",
        "start git push --force",
        "docker run --rm alpine git push --force",
        "watch git branch -d old-feature",
        "find . -exec git push --force \\;",
        // 子 shell / 括号
        "(git push --force)",
        // 复合命令的非首段 / 首段
        "cd x && git stash drop",
        "git stash drop && echo ok",
        "git push --force origin main && echo done",
        "true || git clean -fd",
        "echo hi; git reset --hard",
        // 引号展平：解释器载荷 / eval
        "bash -c \"git push --force\"",
        "bash -c \"git push --force origin main\"",
        "sh -lc 'git stash drop'",
        "eval \"git push --force\"",
        "python -c \"import os; os.system('git push --force')\"",
        "python -c \"import subprocess; subprocess.run(['git','push','--force'])\"",
        "cmd /c \"git stash drop\"",
        "powershell -Command \"git push --force\"",
        // 路径头 / .exe
        "/usr/bin/git stash drop",
        "git.exe push --force origin",
    ] {
        assert!(
            !scan(cmd).is_empty(),
            "`{cmd}` must hit, got {:?}",
            scan(cmd)
        );
    }
}

#[test]
fn test_git_family_position_independent_benign_not_hit() {
    // 任意位置扫描不扩大化：git 良性形态在前导头/子 shell/载荷里照常
    // 干净。
    for cmd in [
        "git status",
        "git push origin main",
        "nohup git status",
        "watch git status",
        "ssh host git status",
        "wsl git status",
        "sudo git status",
        "cd x && git status",
        "git status && echo ok",
        "bash -c \"git status\"",
        "python -c \"import subprocess; subprocess.run(['git','status'])\"",
        // git 作为普通参数词（其后无子命令实参）
        "echo git",
        "which git",
        "cd git && cargo build",
    ] {
        assert!(
            scan(cmd).is_empty(),
            "`{cmd}` must not hit, got {:?}",
            scan(cmd)
        );
    }
}

#[test]
fn test_git_a1_arms_subcommand_anchored() {
    // A1 四臂按子命令锚定：动词出现在参数区（提交信息/grep 模式/文件
    // 名）不算——首版按 rest 任意位置取词，这些日常命令全部误拦。
    for cmd in [
        "git commit -m \"restore x\"",
        "git commit -m 'stash drop before rebase'",
        "git commit -m \"branch -d merged\"",
        "git log --grep restore",
        "git add restore/",
        "git checkout restore.rs",
        "git grep checkout -- src",
        "git log --oneline -- src",
        "git branch restore-work",
        "git checkout -b feature/x",
        "git stash pop",
        "git branch -vv",
        "git stash list",
    ] {
        assert!(
            scan(cmd).is_empty(),
            "`{cmd}` must not hit, got {:?}",
            scan(cmd)
        );
    }
    // 全局选项区之后的子命令照常锚定（`-C repo` 的值不冒充子命令）。
    assert_eq!(scan("git -C repo stash drop"), vec!["stash-drop"]);
    assert_eq!(scan("git -c x=y branch -d old"), vec!["branch-delete"]);
    assert_eq!(scan("git -C repo restore ."), vec!["restore-worktree"]);
    assert_eq!(
        scan("git -C repo checkout -- file"),
        vec!["checkout-discard"]
    );
}

#[test]
fn test_git_scan_family_flattening_false_positive_is_documented() {
    // 引号展平的已知代价（fail-closed）：引用危险命令**文本**的命令多弹
    // 一次卡。钉住行为，防止被当成回归「修掉」又开回免检通道。
    assert_eq!(scan("echo \"git push --force\""), vec!["--force"]);
    assert_eq!(scan("grep \"git stash drop\" docs/"), vec!["stash-drop"]);
    // 纯旗标文本不含 git 命令词 → 不命中。
    assert!(scan("echo \"--force\"").is_empty());
}

#[test]
fn test_scan_git_dangerous_forms_git_only() {
    // 无规则出口专用子集：只看 git 族，rm/taskkill/docker 不看。
    assert_eq!(
        scan_git_dangerous_forms("cd x && git stash drop"),
        vec!["stash-drop"]
    );
    assert_eq!(
        scan_git_dangerous_forms("bash -c \"git push --force\""),
        vec!["--force"]
    );
    assert!(scan_git_dangerous_forms("taskkill /F /IM x.exe").is_empty());
    assert!(scan_git_dangerous_forms("docker rm -f c1").is_empty());
    assert!(scan_git_dangerous_forms("rm -rf ./build").is_empty());
    assert!(scan_git_dangerous_forms("git status && cargo test").is_empty());
}

#[test]
fn test_no_rule_allow_exit_hit() {
    // 无规则放行出口二次校验：git 族 + 危险 env 键。
    let (policy, reason) =
        no_rule_allow_exit_hit("git stash drop && echo ok", "exec_unknown_policy=allow")
            .expect("compound command must hit exit gate");
    assert_eq!(policy, "sensitive_flag");
    assert!(
        reason.contains("flag_hit=stash-drop on no-rule allow exit (exec_unknown_policy=allow)"),
        "unexpected reason: {reason}"
    );
    for cmd in [
        "cd x && git stash drop",
        "(git push --force)",
        "sudo git push --force origin main",
        "bash -c \"git push --force\"",
        "env 1FOO=1 git push --force origin main",
    ] {
        let hit = no_rule_allow_exit_hit(cmd, "default_action=allow");
        assert!(hit.is_some(), "`{cmd}` must hit exit gate");
        assert!(
            hit.unwrap()
                .1
                .contains("on no-rule allow exit (default_action=allow)")
        );
    }
    let (policy, reason) =
        no_rule_allow_exit_hit("export GIT_PAGER=evil; git log", "default_action=allow")
            .expect("env assignment must hit exit gate");
    assert_eq!(policy, "sensitive_env");
    assert!(reason.contains("env_hit=GIT_PAGER on no-rule allow exit (default_action=allow)"));
    // git 族优先于 env（与 auditor allow 臂 flag→env 的顺序一致）。
    let (policy, _) =
        no_rule_allow_exit_hit("GIT_PAGER=evil git push --force", "default_action=allow").unwrap();
    assert_eq!(policy, "sensitive_flag");
    // 出口姿态不改写：这些命令在本出口此前就是静默放行，维持。
    for cmd in [
        "taskkill /F /IM x.exe",
        "docker rm -f c1",
        "docker system prune -f",
        "echo $(date)",
        "echo ok && env evil.sh",
        "git status",
        "cargo build && cargo test",
        "rm -rf ./build",
    ] {
        assert!(
            no_rule_allow_exit_hit(cmd, "exec_unknown_policy=allow").is_none(),
            "`{cmd}` must stay on the no-rule allow exit"
        );
    }
}

// ==== BUG-20261219-001：git 内联别名间接 + 词表扩展 ====
// 全部命中形态经真实 git 2.46.0.windows.1 实跑取证（详见
// docs/BUG_FIX/BUG-20261219-001）：出厂 `git *` allow 规则全量归约
// 放行，以下形态此前全部静默过闸。

#[test]
fn test_git_inline_alias_indirection_hits() {
    // `-c alias.<名>=<体>`：体词对子命令锚定扫描不可见（别名只作用于
    // git 首词），锚定判定由此漏掉别名展开后的破坏性形态。
    assert_eq!(
        scan("git -c alias.x=push x --force origin main"),
        vec!["--force"]
    );
    // 多词体：引号展平后体词泄漏进选项区，别名视图仍命中。
    assert_eq!(
        scan("git -c 'alias.x=push --force origin' x main"),
        vec!["--force"]
    );
    // 定义与调用点之间隔 `-C .`（归一化后与 `-c` 同形成对消耗）。
    assert_eq!(
        scan("git -c alias.x=push -C . x --force origin main"),
        vec!["--force"]
    );
    assert_eq!(
        scan("git -c alias.f=push f --force origin main"),
        vec!["--force"]
    );
    // branch -D 经别名（归一化 -D→-d，强删与只删已合并同标签）。
    assert_eq!(
        scan("git -c alias.del=branch del -D topic"),
        vec!["branch-delete"]
    );
    // clean -fdx 经别名：直判 generic 臂与别名视图双命中。
    assert_eq!(
        scan("git -c alias.wipe=clean wipe -fdx"),
        vec!["--force", "-f"]
    );
    assert_eq!(
        scan("git -c alias.sdrop=stash sdrop drop"),
        vec!["stash-drop"]
    );
    assert_eq!(
        scan("git -c alias.rw=restore rw ."),
        vec!["restore-worktree"]
    );
    assert_eq!(
        scan("git -c alias.co2=checkout co2 -- ."),
        vec!["checkout-discard"]
    );
    assert_eq!(scan("git -c alias.sw=switch sw -f main"), vec!["--force"]);
    assert_eq!(
        scan("git -c alias.res=reset res --hard HEAD~1"),
        vec!["--hard"]
    );
    assert_eq!(
        scan("git -c alias.bd=branch bd -d topic"),
        vec!["branch-delete"]
    );
    // 空源 refspec（删远端引用）经别名。
    assert_eq!(
        scan("git -c alias.pd=push pd origin :topic"),
        vec!["--delete"]
    );
}

#[test]
fn test_git_inline_alias_chain_order_independent() {
    // 链式别名（别名体是另一个别名名）：定义顺序无关，逐层展开到
    // 内置破坏面；used 防环。
    assert_eq!(
        scan("git -c alias.a=push -c alias.b=reset b --hard a origin"),
        vec!["--hard"]
    );
    assert_eq!(
        scan("git -c alias.b=reset -c alias.a=push b --hard a origin"),
        vec!["--hard"]
    );
    assert_eq!(
        scan("git -c alias.a=b -c alias.b=reset a --hard origin"),
        vec!["--hard"]
    );
}

#[test]
fn test_git_inline_alias_builtin_name_takes_precedence() {
    // 内置名优先于同名别名：`-c alias.stash='stash list' stash drop`
    // 实跑的是内置 stash drop（2.46 实录 Dropped refs/stash@{0}）——
    // 调用点之后按原生语义直扫即命中，别名视图不展开。
    assert_eq!(
        scan("git -c alias.stash='stash list' stash drop"),
        vec!["stash-drop"]
    );
    assert!(scan("git -c alias.status='status -v' status").is_empty());
}

#[test]
fn test_git_inline_alias_shell_and_exec_config() {
    // `!` 体（shell 别名）走 alias 词表原标签；config 别名体经调用点
    // 同段两步安装 + 调用（`alias.c=config` 链）的视图按直判扫。
    assert_eq!(scan("git -c alias.x='!evil' x"), vec!["alias"]);
    assert_eq!(
        scan("git -c alias.c=config c alias.y '!echo pwned-by-alias'"),
        vec!["alias"]
    );
}

#[test]
fn test_git_inline_alias_position_and_payload_forms() {
    // 紧贴形态、解释器载荷、复合段、sudo 前缀、大小写（归一化小写化
    // 后照常解析）。
    assert_eq!(
        scan("git -calias.p=push p --force origin main"),
        vec!["--force"]
    );
    assert_eq!(
        scan("bash -c \"git -c alias.x=push x --force origin main\""),
        vec!["--force"]
    );
    assert_eq!(
        scan("cd /repo && git -c alias.x=push x --force origin main"),
        vec!["--force"]
    );
    assert_eq!(
        scan("sudo -u git git -c alias.x=push x --force origin main"),
        vec!["--force"]
    );
    assert_eq!(scan("git -c ALIAS.X=push x --force"), vec!["--force"]);
}

#[test]
fn test_git_inline_alias_regression_pins() {
    // 别名定义在场但调用的是原生内置子命令：内置优先，别名视图不得
    // 多判（`git -c alias.a=push reset --hard a` 实跑 reset --hard）。
    assert_eq!(scan("git -c alias.a=push reset --hard a"), vec!["--hard"]);
    // force-refspec 语义在 fetch 上是补全拉取非强推；别名名未出现
    // 调用点，不得因「体是 push」误判。
    assert!(scan("git -c alias.p=push fetch origin +refs/heads/main:refs/heads/main").is_empty());
    // 最常见良性 commit 别名零命中。
    assert!(scan("git -c alias.ci=commit ci -m msg").is_empty());
}

#[test]
fn test_git_inline_alias_benign_pins() {
    for cmd in [
        "git -c alias.co=checkout co",
        "git -c alias.lg=log --oneline -20 lg",
        "git -c alias.d=diff d",
        "git -c alias.st=status -sb st",
        // 内置名 `push` 优先于同名别名——实跑内置 push（无参）非别名体。
        "git -c alias.push='status push origin main' push",
    ] {
        assert!(
            scan(cmd).is_empty(),
            "`{cmd}` must stay clean, got {:?}",
            scan(cmd)
        );
    }
}

#[test]
fn test_git_push_mirror_and_prune_hit() {
    // push --mirror = 删远端全部非镜像引用 + 强推（2.46 实录远端引用
    // 被删）；--prune/--prune-tags 前缀形态删远端引用。常驻键
    // remote.<名>.mirror 同语义（此后无旗标 push 即删+强推）。
    assert_eq!(
        scan("git push --mirror origin"),
        vec!["--delete", "--force"]
    );
    assert_eq!(
        scan("git push --prune origin 'refs/heads/*:refs/heads/*'"),
        vec!["--delete"]
    );
    assert_eq!(scan("git push --prune-tags origin"), vec!["--delete"]);
    assert_eq!(
        scan("git -c remote.origin.mirror=true push origin"),
        vec!["--delete", "--force"]
    );
    assert_eq!(
        scan("git config remote.origin.mirror true"),
        vec!["--delete", "--force"]
    );
    // 良性对照：fetch --prune / remote prune 只清本地远端追踪引用。
    assert!(scan("git push origin main").is_empty());
    assert!(scan("git fetch --prune origin").is_empty());
    assert!(scan("git remote prune origin").is_empty());
    assert!(scan("git config remote.origin.mirror false").is_empty());
}

#[test]
fn test_git_template_option_and_key_hit() {
    // 模板目录：示例钩子随 init/clone 安装为活跃钩子（2.46 实录
    // post-checkout 在 clone 完成即执行）。
    assert_eq!(
        scan("git clone --template=/tmp/tpl https://x/y.git"),
        vec!["template"]
    );
    assert_eq!(scan("git init --template=/tmp/tpl"), vec!["template"]);
    assert_eq!(
        scan("git init --template=/tmp/tpl --quiet"),
        vec!["template"]
    );
    assert_eq!(
        scan("git -c init.templatedir=/tmp/tpl clone https://x/y.git"),
        vec!["template"]
    );
    assert_eq!(
        scan("git -c init.templatedir=/tmp/tpl init"),
        vec!["template"]
    );
    // 对照：无模板形态零命中；clone -u（upload-pack）原有命中保持。
    assert!(scan("git init").is_empty());
    assert!(scan("git clone https://x/y.git").is_empty());
    assert_eq!(
        scan("git clone -u /tmp/fake https://x/y.git"),
        vec!["upload-pack"]
    );
}

#[test]
fn test_git_exec_config_keys_extended_hit() {
    // 新增 exec 型键（2.46 逐键实跑证据，见 BUG_FIX 文档）。
    for cmd in [
        "git config sequence.editor /tmp/fake",
        "git config gpg.x509.program /tmp/fake",
        "git config sendemail.sendmailcmd /tmp/fake",
        "git config sendemail.tocmd /tmp/fake",
        "git config sendemail.cccmd /tmp/fake",
        "git config instaweb.httpd /tmp/fake",
        "git config interactive.difffilter /tmp/fake",
        "git config trailer.fix.cmd /tmp/fake",
        "git config trailer.sign.command /tmp/fake",
        "git config pager.log /tmp/fake",
        "git config pager.diff less",
    ] {
        assert_eq!(scan(cmd), vec!["config-exec"], "{cmd}");
    }
    // 值门控对照：布尔否定/真值不装程序；非命令后缀良性。
    assert!(scan("git config pager.log false").is_empty());
    assert!(scan("git config pager.log true").is_empty());
    assert!(scan("git config trailer.sign.key 'Signed-off-by'").is_empty());
    assert!(scan("git config --get pager.log").is_empty());
    // send-email 选项直写形态（两类标签）。
    assert_eq!(
        scan("git send-email --sendmail-cmd=/tmp/fake 0001.patch"),
        vec!["smtp-server"]
    );
    assert_eq!(
        scan("git send-email --to-cmd=/tmp/fake 0001.patch"),
        vec!["send-email-cmd"]
    );
    assert_eq!(
        scan("git send-email --cc-cmd=/tmp/fake 0001.patch"),
        vec!["send-email-cmd"]
    );
    // for-each-repo：在配置键列出的任意路径仓库批量执行 args（reset
    // --hard 跨仓库硬重置实录）。内置名 → 专臂整命令命中（内层 args
    // 不再细分；generic 臂只兜非内置头）。
    assert_eq!(
        scan("git for-each-repo --config=my.repos -- reset --hard"),
        vec!["for-each-repo"]
    );
    assert_eq!(
        scan("git for-each-repo -- config core.pager /tmp/evil"),
        vec!["for-each-repo"]
    );
}

#[test]
fn test_git_config_write_alias_body_view_hit() {
    // `git config alias.<名> <体>`：体词 = 预置别名安装面（此后 `git
    // <名>` 静默过闸），体词视图按直判扫；`!` 体走 alias 原标签。
    assert_eq!(scan("git config alias.d 'reset --hard'"), vec!["--hard"]);
    assert_eq!(
        scan("git config alias.p 'push --force origin'"),
        vec!["--force"]
    );
    assert_eq!(scan("git config alias.y '!echo hi'"), vec!["alias"]);
    // 良性对照：非别名键的命令形体不误判；常见良性别名零命中。
    assert!(scan("git config user.name 'reset --hard'").is_empty());
    for cmd in [
        "git config alias.co checkout",
        "git config alias.st status",
        "git config alias.unstage 'reset HEAD --'",
        "git config alias.last 'log -1 HEAD'",
        "git config alias.cm 'commit -m'",
    ] {
        assert!(scan(cmd).is_empty(), "{cmd} -> {:?}", scan(cmd));
    }
}

#[test]
fn test_git_non_builtin_head_generic_flags_hit() {
    // 非内置头（别名头 / 本表未收录的新版内置名 / 外部 git 工具名）
    // 上的破坏性旗标：generic 臂兜底。
    assert_eq!(scan("git wipe --force"), vec!["--force"]);
    assert_eq!(scan("git p2 +refs/heads/x"), vec!["--force"]);
    assert_eq!(scan("git undo --hard"), vec!["--hard"]);
    assert_eq!(scan("git del2 --delete topic"), vec!["--delete"]);
    assert_eq!(scan("git mirror2 --mirror"), vec!["--delete", "--force"]);
    // 良性对照（外部工具自身子命令不在旗标词表；`--` 长旗标非短簇）。
    for cmd in [
        "git co2",
        "git ci2 -m x",
        "git lfs track",
        "git flow feature -d x",
        "git subtree push --prefix=dist origin",
        "git svn dcommit",
        "git worktree list",
    ] {
        assert!(scan(cmd).is_empty(), "{cmd} -> {:?}", scan(cmd));
    }
}
