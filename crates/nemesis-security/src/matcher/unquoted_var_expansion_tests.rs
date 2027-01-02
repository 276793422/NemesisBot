//! A5 未引号变量展开探测测试（cindy 只读命令 hardening 批次，
//! [`has_unquoted_var_expansion`] / [`pattern_has_unquoted_var`]）。
//!
//! 攻击面：变量**已设**时（环境/继承/父进程注入），未引号 `$名字` /
//! `%VAR%` 展开经 IFS 分词后替换——`git push $X` 在 `$X=--force` 下实际
//! 执行 force push，静态 allow 规则与 flag 二次校验看见的都是展开前
//! 字面文本 = 静默放行洞。探测只服务自动放行两臂（规则 allow 遍 /
//! 审批记忆），出口闸不接（零误伤界既有拍板）。

use super::*;

fn varex(target: &str) -> bool {
    has_unquoted_var_expansion(target)
}

// ===== 命中：裸 `$名字`（注入旗标/参数的展开面）=====

#[test]
fn test_hits_bare_dollar_name_any_position() {
    // 论元位展开注入旗标（A5 精确攻击面：$X=--force）。
    assert!(varex("git push $X"));
    assert!(varex("git push origin $BRANCH"));
    // 旗标位融合：`--$X` 在 X=force 下拼出 `--force`。
    assert!(varex("git push --$X"));
    assert!(varex("rm -r$SUFFIX ."));
    // mid-token 融合：`git$X` 在已设变量下拼出新命令词。
    assert!(varex("git$X status"));
    // 段首命令词位。
    assert!(varex("$CMD -rf ."));
    // 复合段第二段。
    assert!(varex("echo hi && rm $TARGET"));
    // env 赋值值位（展开发生在赋值求值时）。
    assert!(varex("FOO=$BAR cargo build"));
    // `$_`（名为 `_` 的特殊参数）也命中：bash 会把 `_` 导出到子进程
    // 环境（父进程注入面），且 `echo --force; git push $_` 两段式在同
    // 一 shell 内即可注入旗标——与严格面（按「未设展开为空」前提豁免
    // 裸 $名字）的分歧是 A5 前提不同：A5 假设变量已设，`_` 就是名字。
    assert!(varex("git push $_"));
}

// ===== 命中：cmd.exe `%VAR%`（任意位置，含单引号段内）=====

#[test]
fn test_hits_percent_var_anywhere_including_single_quotes() {
    assert!(varex("echo %TEMP%"));
    assert!(varex("git push %FLAGS%"));
    // cmd.exe 不认 `'` 为引号——单引号段内照样展开（两 shell 语义
    // 不对称，从严）。
    assert!(varex("echo '%TEMP%'"));
    assert!(varex("echo '%HOME' %TEMP%"));
    // mid-token（cmd 展开发生在任意位置）。
    assert!(varex("run %TOOL%.exe"));
    // 赋值值位。
    assert!(varex("PATH=%NEW%; app.exe"));
}

// ===== 豁免：单引号段内的 `$名字`（POSIX 字面量）=====

#[test]
fn test_single_quote_exempts_dollar_name() {
    // 计划钦定良性对照。
    assert!(!varex("echo '$HOME'"));
    assert!(!varex("grep '$pattern' file.txt"));
    // 段尾单引号闭合后裸区恢复探测。
    assert!(!varex("echo '$HOME' && ls"));
    assert!(varex("echo '$HOME' && ls $REAL"));
    // 撇号所有格：POSIX 语义下引号区延伸到下一个 `'`，其间 `$` 确为
    // 字面量（真 sh 里该命令能跑且 $LITERAL 不展开）。
    assert!(!varex("echo it's $LITERAL' more"));
}

// ===== 豁免：双引号不豁免（POSIX 双引号恰恰允许展开）=====

#[test]
fn test_double_quote_does_not_exempt() {
    assert!(varex("echo \"$HOME\""));
    assert!(varex("git commit -m \"$MSG\""));
    assert!(varex("run \"%FLAGS%\""));
    // 双引号内的 `%` 展开照收（cmd 的 `"` 不拦 % 展开）。
    assert!(varex("echo \"%TEMP%\""));
}

// ===== 豁免：静态 `$` 形态与 `%%` / 孤立 `%` =====

#[test]
fn test_static_dollar_forms_and_percent_escapes_clean() {
    // 与严格面 exclusions 同口径：`$?`/`$$`/`$#`/`$0`/`$-` 展开值非
    // 名字形态（数字/shell 名/旗标串），注入不了旗标词（`$_` 例外——
    // 见 hits 组：`_` 是真实导出变量名，A5 前提下必须收）。
    assert!(!varex("echo $?"));
    assert!(!varex("echo $$"));
    assert!(!varex("echo $0"));
    assert!(!varex("echo $#"));
    assert!(!varex("echo $-"));
    // `${`/`$(`由严格面承接，本函数不重复收（两函数 OR 接线）。
    assert!(!varex("ls ${HOME}"));
    assert!(!varex("echo $(date)"));
    // `%%` 成对豁免（batch 字面百分号）。
    assert!(!varex("echo 100%% done"));
    assert!(!varex("for %%f in (*.txt) do echo %%f"));
    // 孤立 `%`（无闭合）。
    assert!(!varex("echo 50%"));
    assert!(!varex("echo \"100%\""));
    assert!(!varex("progress: 42% done"));
    // 纯良性基线。
    assert!(!varex("git status"));
    assert!(!varex("echo hello && cargo test"));
    assert!(!varex("awk '{print $1}' x"));
}

// ===== 诚实边界（fail-closed 误判钉死，不静默漂移）=====

#[test]
fn test_false_positive_faces_pinned_fail_closed() {
    // printf/批格式串形似：`%d%` 形态与 `%VAR%` 同构——误判 = 一次
    // 人工卡（与 scan_dangerous_flags 对引用文本同取向）。
    assert!(varex("printf \"%d%%\" 5"));
    // 转义 `\$`（字面量美元）不识别 = 误判命中。
    assert!(varex("echo \\$HOME"));
    // 非标识符变量名（`%ProgramFiles(x86)%`）不命中 = 漏报方向
    // （括号名是系统定义，非攻击者可控注入源）。
    assert!(!varex("run %ProgramFiles(x86)%"));
}

// ===== pattern 豁免臂 =====

#[test]
fn test_pattern_has_unquoted_var() {
    // 粗归约 pattern 无变量 = 不豁免。
    assert!(!pattern_has_unquoted_var("git *"));
    assert!(!pattern_has_unquoted_var("cargo test *"));
    assert!(!pattern_has_unquoted_var("echo *"));
    // pattern 显式含变量形态 = 用户显式放行（显式意志优先）。
    assert!(pattern_has_unquoted_var("git push $branch"));
    assert!(pattern_has_unquoted_var("run %env% *"));
    // pattern 单引号段内 `$` = 匹配字面文本，非显式放行变量。
    assert!(!pattern_has_unquoted_var("echo '$HOME' *"));
}
