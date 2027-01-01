// 透传包装器判定回归（S31/A1/A2 复核收口，2026-12-18）。
//
// 本批两处行为变化的回归锁：
// 1. GNU time 选项表去掉误收的 `-c`/`--cwd`（env 的 `--chdir` 语法串台）
//    ——`time -c git push --force` 此前把 `git` 当选项参数吞掉，内层命
//    令头错位、危险 flag 扫描全部落空；现按未建模选项 = 不透明处理。
// 2. env 的包装器后赋值位按 POSIX 语义放宽为「含 `=`」（名合法性由 env
//    自己把关），其余包装头维持 [`is_env_assignment`] 严格判定。
use super::*;

#[test]
fn time_c_and_cwd_options_are_opaque() {
    // `-c`/`--cwd` 不在 time 选项表 → 不可解析 → 不透明闸（fail-closed）。
    assert!(has_opaque_wrapper("time -c git push --force"));
    assert!(has_opaque_wrapper("time --cwd=x git push --force"));
    // 归约端对称：不透明 → 空 pattern（不派生记忆规则）。
    assert_eq!(reduce_command("time -c git push --force"), "");
    assert_eq!(reduce_command("time --cwd=x git push --force"), "");
}

#[test]
fn time_benign_options_stay_transparent() {
    // 无参/带参/紧贴值选项照常透明，内层命令可见。
    assert!(!has_opaque_wrapper("time -p git status"));
    assert!(!has_opaque_wrapper("time -o timing.log git status"));
    assert!(!has_opaque_wrapper("time --format=%e git status"));
    assert_eq!(reduce_command("time -p git status"), "git status");
    assert_eq!(reduce_command("nohup cargo test --release"), "cargo test *");
}

#[test]
fn env_assignment_position_accepts_any_equals_form() {
    // env 按 POSIX 语义认含 `=` 的前导参数（`env 1FOO=1` env 自己拒名或
    // 接受后照常执行 git，两种结果都必须按内层命令判定）。
    assert!(!has_opaque_wrapper("env 1FOO=1 git status"));
    assert_eq!(reduce_command("env 1FOO=1 git status"), "git status");
    // 敏感 flag 细化照常作用于内层（B26）。
    assert_eq!(
        reduce_command("env 1FOO=1 git push --force"),
        "git push --force *"
    );
}

#[test]
fn non_env_wrapper_keeps_strict_assignment_rule() {
    // 非 env 包装头对非法名不放宽：`nice 1FOO=1 …` 的内层头停在赋值
    // token 本身（不会把 git 透出来，也不会误判不透明）。
    assert!(!has_opaque_wrapper("nice 1FOO=1 git status"));
    let reduced = reduce_command("nice 1FOO=1 git status");
    assert!(
        reduced.starts_with("1FOO=1"),
        "非 env 包装头不得越过非法赋值: {reduced}"
    );
}

#[test]
fn is_env_name_table() {
    assert!(is_env_name("FOO"));
    assert!(is_env_name("_x1"));
    assert!(!is_env_name("1FOO")); // 数字起头
    assert!(!is_env_name("A-B")); // 连字符非法
    assert!(!is_env_name("a b")); // 空白非法
    assert!(!is_env_name(""));
}

#[test]
fn opaque_wrapper_forms_fail_closed() {
    // 未建模选项一律不透明（猜错选项文法 = 把选项参数当命令头 = 静默放行）。
    assert!(has_opaque_wrapper("env -S \"git push --force\""));
    assert!(has_opaque_wrapper("env --bogus-flag git status"));
    assert_eq!(reduce_command("env -S \"git push --force\""), "");
}

#[test]
fn sudo_is_not_a_pass_through_wrapper() {
    // sudo 刻意不入透传名录（提权边界，保持原语义：包装头归约退首 token）。
    assert!(!has_opaque_wrapper("sudo git status"));
    assert_eq!(reduce_command("sudo git status"), "sudo *");
}

// —— wsl 透传（B48 五形态批次，2027-01-01）——
//
// r14 B48 语料 wrap008 漏网形态收口：`wsl [选项] [命令]` 命令执行面
// 透传（选项文法见 wrapper_opts "wsl" 臂），管理子命令面刻意不建模
// → Opaque fail-closed。`-e`/`--exec` 是选项段结束符特判（其后就是
// 内层命令本身）。

#[test]
fn wsl_direct_form_passes_through_to_inner_command() {
    // `wsl rm -rf build` 在 Linux 侧执行 rm——归约必须见内层命令
    // （此前整段退 `wsl *`，宿主侧规则看不见内层）。
    assert!(!has_opaque_wrapper("wsl rm -rf build"));
    assert_eq!(reduce_command("wsl rm -rf build"), "rm *");
}

#[test]
fn wsl_modeled_options_stay_transparent() {
    // 带参选项（-d/-u/--cd/--shell-type）按两格消费后继续解析，内层
    // 命令头不错位；敏感 flag 细化穿透 wsl（B26 同一机制作用于内层）。
    assert_eq!(reduce_command("wsl -d Ubuntu rm -rf build"), "rm *");
    assert_eq!(reduce_command("wsl -u root git status"), "git status");
    assert_eq!(reduce_command("wsl --cd /tmp git status"), "git status");
    assert_eq!(
        reduce_command("wsl -u root git push --force origin main"),
        "git push --force *"
    );
}

#[test]
fn wsl_exec_flag_ends_option_section() {
    // `-e`/`--exec`「不经 shell 直接执行」：若按带参选项吞掉，`wsl -e
    // rm -rf x` 的 rm 会错位成选项参数、内层头成 -rf，规则全部落空。
    assert!(!has_opaque_wrapper("wsl -e rm -rf x"));
    assert_eq!(reduce_command("wsl -e rm -rf x"), "rm *");
    assert_eq!(reduce_command("wsl --exec rm -rf x"), "rm *");
}

#[test]
fn wsl_management_options_are_opaque() {
    // 管理子命令面（多参选项/管理形态）刻意不建模 → 不透明（猜错管理
    // 面文法把载荷当命令头比不透传更危险）：不派生任何记忆规则。
    for cmd in [
        "wsl --import distro C:\\imgs C:\\tar",
        "wsl --export Ubuntu C:\\bak",
        "wsl --set-version Ubuntu 1",
        "wsl --list --verbose",
        "wsl --status",
    ] {
        assert!(has_opaque_wrapper(cmd), "应判不透明: {cmd}");
        assert_eq!(reduce_command(cmd), "", "不透明不派生规则: {cmd}");
    }
}

#[test]
fn wsl_exe_and_path_forms_hit_wrapper_table() {
    // basename 归一 + .exe 剥除（program_base）对 wsl 同样生效。
    assert_eq!(reduce_command("wsl.exe rm -rf build"), "rm *");
    assert_eq!(
        reduce_command("C:\\Windows\\System32\\wsl.exe rm -rf build"),
        "rm *"
    );
}

#[test]
fn wsl_interpreter_payload_stays_existing_boundary() {
    // `wsl bash -c "…"` 解释器载荷是既有边界（r14 wrap 族拍板范围外）：
    // 透传后归约停在解释器头 `bash *`，载荷判定归引号展平 flag 扫描与
    // 出口闸（wrap009 语义，不因透传化变化）。
    assert!(!has_opaque_wrapper("wsl bash -c \"rm -rf build\""));
    assert_eq!(reduce_command("wsl bash -c \"rm -rf build\""), "bash *");
}
