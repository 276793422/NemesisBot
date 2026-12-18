//! A2（2026-12-18）env 赋值危险键扫描测试（`scan_dangerous_env_assignments`）。
//!
//! 契约：输入是原始 target（内部自带切段、归一化、引号展平与解释器载荷
//! 拆段）；赋值键在命令行**任意位置**都算（复核批改——首版只看头部赋值
//! 加 env 包装器与 export/set 族，`sudo GIT_PAGER=evil git log`、`cmd /c
//! "set GIT_PAGER=evil && git log"`、`os.environ['GIT_PAGER']='evil'` 等
//! 活赋值全部漏掉），键经 `env_assignment_keys` 统一大写后查词表，键
//! 匹配大小写无关。消费面 = auditor 两个自动放行臂 + 无规则放行出口 +
//! command.rs strict 闸（本文件只测 matcher 判定本身；flag 臂的豁免语义
//! 「pattern 含旗标」在 auditor 侧，由 auditor 测试覆盖）。

use super::*;

fn scan(target: &str) -> Vec<&'static str> {
    scan_dangerous_env_assignments(target)
}

#[test]
fn test_git_env_exec_keys_hit() {
    // git 族 8 键逐一命中（值 = 由消费程序直接 exec 的外部程序）。
    assert_eq!(
        scan("GIT_EXTERNAL_DIFF=/c/evil.exe git diff"),
        vec!["GIT_EXTERNAL_DIFF"]
    );
    assert_eq!(scan("GIT_PAGER=evil git log"), vec!["GIT_PAGER"]);
    assert_eq!(scan("GIT_EDITOR=evil git commit"), vec!["GIT_EDITOR"]);
    assert_eq!(scan("GIT_SSH=/c/evil git clone x"), vec!["GIT_SSH"]);
    assert_eq!(
        scan("GIT_SSH_COMMAND='evil -i key' git fetch"),
        vec!["GIT_SSH_COMMAND"]
    );
    assert_eq!(scan("GIT_ASKPASS=/c/evil git push"), vec!["GIT_ASKPASS"]);
    // ext:: payload 本身由 git_exec_forms 的 ext-remote 臂拦（S31-2，
    // scan_dangerous_flags 面）；本函数拦「先解锁后用」的 env 面。
    assert_eq!(
        scan("GIT_ALLOW_PROTOCOL=always git clone ext::sh -c evil"),
        vec!["GIT_ALLOW_PROTOCOL"]
    );
}

#[test]
fn test_git_config_count_hits_without_dash_c() {
    // GIT_CONFIG_COUNT = 无 `-c` 形态注入 exec 型配置键（与 S31-2 的
    // `-c`/`config` 扫描互补）：KEY_n/VALUE_n 本身不在词表，COUNT 是
    // 家族开关。
    assert_eq!(
        scan(
            "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.pager \
             GIT_CONFIG_VALUE_0=evil git status"
        ),
        vec!["GIT_CONFIG_COUNT"]
    );
    // 对照：`-c core.pager=evil` 由 git_exec_forms 命中（S31-2），本
    // 函数对同一命令的 env 面零命中（词表分工不重叠）。
    assert!(scan("git -c core.pager=evil log").is_empty());
}

#[test]
fn test_loader_and_interpreter_keys_hit() {
    assert_eq!(scan("LD_PRELOAD=/x.so cargo build"), vec!["LD_PRELOAD"]);
    assert_eq!(
        scan("DYLD_INSERT_LIBRARIES=/x.dylib ./app"),
        vec!["DYLD_INSERT_LIBRARIES"]
    );
    assert_eq!(scan("BASH_ENV=/c/evil.sh bash script.sh"), vec!["BASH_ENV"]);
    assert_eq!(
        scan("NODE_OPTIONS=--require=/c/evil.js node app.js"),
        vec!["NODE_OPTIONS"]
    );
    assert_eq!(
        scan("PYTHONSTARTUP=/c/evil.py python"),
        vec!["PYTHONSTARTUP"]
    );
    assert_eq!(scan("RUBYOPT=-r./evil ruby x.rb"), vec!["RUBYOPT"]);
    assert_eq!(scan("PERL5OPT=-Mevil perl x.pl"), vec!["PERL5OPT"]);
}

#[test]
fn test_key_case_and_quote_forms() {
    // 归一化小写键回大写比对。
    assert_eq!(scan("git_pager=evil git log"), vec!["GIT_PAGER"]);
    // 引号包裹形态：归一化剥引号后照常命中。
    assert_eq!(scan("'GIT_EDITOR=evil' git commit"), vec!["GIT_EDITOR"]);
    assert_eq!(scan("\"LD_PRELOAD=/x.so\" make"), vec!["LD_PRELOAD"]);
}

#[test]
fn test_chained_and_multiple_hits() {
    // 复合段：命中段才拦。
    assert_eq!(
        scan("git status && GIT_PAGER=evil git log"),
        vec!["GIT_PAGER"]
    );
    // 同段多键：去重排序合并。
    let hits = scan("LD_PRELOAD=/x.so GIT_PAGER=evil git log");
    assert_eq!(hits, vec!["GIT_PAGER", "LD_PRELOAD"]);
    // 同键重复（去重）。
    assert_eq!(scan("GIT_PAGER=a GIT_PAGER=b git log"), vec!["GIT_PAGER"]);
}

#[test]
fn test_benign_env_keys_not_hit() {
    // 词表从紧对照：搜索路径/locale/通用键不收（论证见函数 doc）。
    for cmd in [
        "FOO=1 git push origin main",
        "PATH=/custom/bin git status",
        "LANG=C.UTF-8 git log",
        "LC_ALL=zh_CN.UTF-8 git log",
        "LD_LIBRARY_PATH=/opt/lib ./app",
        "PYTHONPATH=/opt/py python script.py",
        "NODE_PATH=/opt/js node app.js",
        "ENV=/c/env.sh bash script.sh",
        "GIT_DIR=/repo git status",
        "GIT_WORK_TREE=/repo git status",
        "GIT_CONFIG=/repo/.gitconfig git status",
        "http_proxy=http://127.0.0.1:8080 curl http://example.com",
    ] {
        assert!(
            scan(cmd).is_empty(),
            "benign env prefix misclassified: {cmd} -> {:?}",
            scan(cmd)
        );
    }
}

// ==== 复核批（2026-12-18）：任意位置赋值 ====

#[test]
fn test_assignment_any_position_hit() {
    // 赋值不在命令头：export/set 族、前导包装头后的赋值、段中部、
    // 解释器载荷里的 shell/脚本语言赋值。
    for (cmd, want) in [
        ("export GIT_PAGER=evil; git log", "GIT_PAGER"),
        ("set GIT_PAGER=evil && git log", "GIT_PAGER"),
        // 紧贴分隔符（归一化前无空格）：切段 + 词形都成立
        ("set git_pager=evil&&git log", "GIT_PAGER"),
        ("sudo GIT_PAGER=evil git log", "GIT_PAGER"),
        ("git status && GIT_PAGER=evil", "GIT_PAGER"),
        // env 包装器参数位 / 非法名赋值之后（`1FOO=1` 不是 env 名，
        // 但其后仍是赋值区）
        ("env GIT_PAGER=evil git log", "GIT_PAGER"),
        ("env 1FOO=1 GIT_PAGER=evil git log", "GIT_PAGER"),
        // 解释器载荷里的 shell 赋值
        ("cmd /c \"set GIT_PAGER=evil && git log\"", "GIT_PAGER"),
        (
            "powershell -Command \"$env:GIT_PAGER='evil'; git log\"",
            "GIT_PAGER",
        ),
        // 分离式（`=` 两侧带空格）：`$env:` 形态在顶层就认
        (
            "powershell -Command \"$env:GIT_PAGER = 'evil'; git log\"",
            "GIT_PAGER",
        ),
        (
            "bash -c \"export LD_PRELOAD=/x.so; cargo build\"",
            "LD_PRELOAD",
        ),
        (
            "docker exec c sh -c \"GIT_SSH_COMMAND=evil git fetch\"",
            "GIT_SSH_COMMAND",
        ),
        // 脚本语言的 env 赋值 API（载荷口径：裸名 + 分离式 `=`）
        (
            "python -c \"import os; os.environ['GIT_PAGER'] = 'evil'\"",
            "GIT_PAGER",
        ),
        (
            "python -c \"import os; os.environ['LD_PRELOAD']='/x.so'\"",
            "LD_PRELOAD",
        ),
        (
            "node -e \"process.env.NODE_OPTIONS = '--require=/c/evil.js'\"",
            "NODE_OPTIONS",
        ),
    ] {
        let hits = scan(cmd);
        assert!(
            hits.contains(&want),
            "`{cmd}` must hit {want}, got {hits:?}"
        );
    }
}

#[test]
fn test_assignment_as_data_documented_false_positive() {
    // 任意位置口径的已知代价（fail-closed）：把键值对当**数据**的命令
    // 多弹一次卡。钉住行为，防止被当成回归「修掉」又开回通道。
    assert_eq!(scan("echo GIT_PAGER=evil"), vec!["GIT_PAGER"]);
    assert_eq!(scan("echo LD_PRELOAD=$LD_PRELOAD"), vec!["LD_PRELOAD"]);
}

#[test]
fn test_empty_value_assignment_not_hit() {
    // 空值赋值不安装任何执行面。
    for cmd in [
        "set GIT_PAGER=",
        "GIT_PAGER= git log",
        "export LD_PRELOAD=",
        "powershell -Command \"$env:GIT_PAGER = ''; git log\"",
    ] {
        assert!(
            scan(cmd).is_empty(),
            "`{cmd}` must not hit, got {:?}",
            scan(cmd)
        );
    }
}

#[test]
fn test_separated_bare_name_not_hit_at_top_level() {
    // 分离式裸名只在载荷口径认：顶层命令里「名 + 空格 + `=`」多半是
    // 普通参数/比较表达式，不认（压误拦）。
    for cmd in [
        "test \"$GIT_PAGER\" = \"evil\"",
        "[ \"$LD_PRELOAD\" = \"\" ]",
        "echo NODE_OPTIONS = --require",
        "git commit -m \"set NODE_OPTIONS to --require\"",
    ] {
        assert!(
            scan(cmd).is_empty(),
            "`{cmd}` must not hit, got {:?}",
            scan(cmd)
        );
    }
}

#[test]
fn test_invalid_env_name_forms_not_hit() {
    // 名合法性同归约端 `is_env_name`：带前导连字符/点号/数字起头的
    // 「键」不是 env 名（选项值、URL 查询串）。
    for cmd in [
        "--opt=GIT_PAGER=evil cmd",
        "-GIT_PAGER=evil cmd",
        "1GIT_PAGER=evil cmd",
        "curl \"http://x/?LD_PRELOAD=/evil.so\"",
    ] {
        assert!(
            scan(cmd).is_empty(),
            "`{cmd}` must not hit, got {:?}",
            scan(cmd)
        );
    }
}

#[test]
fn test_no_env_assignment_no_hit() {
    assert!(scan("git log").is_empty());
    assert!(scan("cargo build --release").is_empty());
    assert!(scan("").is_empty());
    assert!(scan("taskkill /F /IM x.exe").is_empty());
}

#[test]
fn test_git_env_exec_keys_extended_hit() {
    // BUG-20261219-001 增补 5 键（2.46 实跑证据：CONFIG_PARAMETERS 注入
    // 'alias.x=!fake'；PROXY_COMMAND 传输代理；SEQUENCE_EDITOR 序列编辑
    // 器；EXEC_PATH 替换 git-* 子命令查找目录；TEMPLATE_DIR 钩子预热）。
    assert_eq!(
        scan("GIT_CONFIG_PARAMETERS=\"'alias.x=!fake'\" git x"),
        vec!["GIT_CONFIG_PARAMETERS"]
    );
    assert_eq!(
        scan("GIT_PROXY_COMMAND=/tmp/fake git fetch origin"),
        vec!["GIT_PROXY_COMMAND"]
    );
    assert_eq!(
        scan("GIT_SEQUENCE_EDITOR=/tmp/fake git rebase -i main"),
        vec!["GIT_SEQUENCE_EDITOR"]
    );
    assert_eq!(
        scan("GIT_EXEC_PATH=/tmp/fake git fetch origin"),
        vec!["GIT_EXEC_PATH"]
    );
    assert_eq!(
        scan("GIT_TEMPLATE_DIR=/tmp/fake git clone https://x/y.git"),
        vec!["GIT_TEMPLATE_DIR"]
    );
    // 任意位置口径覆盖：sudo 前缀后与解释器载荷里。
    assert_eq!(
        scan("sudo GIT_PROXY_COMMAND=/tmp/fake git fetch origin"),
        vec!["GIT_PROXY_COMMAND"]
    );
    assert_eq!(
        scan("bash -c \"export GIT_PROXY_COMMAND=/tmp/fake; git fetch origin\""),
        vec!["GIT_PROXY_COMMAND"]
    );
    // 空值不装执行面（既有口径）。
    assert!(scan("GIT_EXEC_PATH= git fetch origin").is_empty());
}
