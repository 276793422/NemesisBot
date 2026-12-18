//! 解释器包装拆段的旗标形态回归（S31 包装形态加固，2026-12-18）。
//!
//! [`extract_interpreter_payloads`] 此前只认精确 token（`bash -c`），三类
//! 真实 shell 形态拆段为空 = 内层载荷整体逃过 deny/ask 词表与危险结构
//! 词表：组合短旗标（`bash -lc`）、紧贴值（`python3 -c'import os'`）、
//! 前缀紧贴引号（`cmd /c"del x"`）。输入统一走 `normalize_exec_command`
//! 模拟真实管道（归一化会剥引号/小写）。

use super::*;

fn payloads(raw: &str) -> Vec<String> {
    extract_interpreter_payloads(&normalize_exec_command(raw))
}

#[test]
fn bundled_short_flags_are_extracted() {
    // POSIX 家族：`-c` 与 login/xtrace/errexit/interactive 捆在一个 `-` 后。
    assert_eq!(payloads("bash -lc 'rm -rf /tmp/x'"), vec!["rm -rf /tmp/x"]);
    assert_eq!(payloads("sh -ec 'echo hi'"), vec!["echo hi"]);
    assert_eq!(payloads("bash -xc 'ls'"), vec!["ls"]);
    assert_eq!(payloads("/bin/sh -ilc 'ls'"), vec!["ls"]);
    // 带路径解释器同口径。
    assert_eq!(payloads("/bin/bash -lc 'ls'"), vec!["ls"]);
    // python：`-I`/`-B` 与 `-c` 捆扎。
    assert_eq!(payloads("python3 -Ic 'import os'"), vec!["import os"]);
    assert_eq!(payloads("python -Bc 'print(1)'"), vec!["print(1)"]);
    // node/perl/ruby 的 `-e` 捆扎。
    assert_eq!(payloads("node -pe '1+1'"), vec!["1+1"]);
    assert_eq!(payloads("perl -ne 'print'"), vec!["print"]);
}

#[test]
fn attached_values_are_extracted() {
    // 紧贴值：getopt 接受 `-cPAYLOAD`（引号紧贴旗标，归一化剥引号后
    // token = `-cimport os`）。
    assert_eq!(payloads("python3 -c'import os'"), vec!["import os"]);
    assert_eq!(payloads("python3 -c import os"), vec!["import os"]);
    assert_eq!(payloads("perl -e'print 1'"), vec!["print 1"]);
    // 紧贴载荷带括号/点号（单 token 里旗标区之后不是纯字母数字）。
    assert_eq!(payloads("python -c\"print(1)\""), vec!["print(1)"]);
    assert_eq!(
        payloads("node -e\"console.log(1)\""),
        vec!["console.log(1)"]
    );
    assert_eq!(
        payloads("python3 -c'__import__(\"os\").system(\"id\")'"),
        vec!["__import__(os).system(id)"]
    );
    // 紧贴值 + 后续 token 一并入载荷。
    assert_eq!(payloads("sh -c'echo' hi"), vec!["echo hi"]);
}

#[test]
fn payload_spacing_matches_normalized_command() {
    // 载荷 = 归一化串里旗标之后的原文切片：不得在载荷中间多出空格
    // （`import  os` 打不中 `*import os*` 形态的 deny 规则）。
    let raw = "python3 -c'import os; os.system(\"id\")'";
    let normalized = normalize_exec_command(raw);
    let want = normalized.strip_prefix("python3 -c").unwrap();
    assert_eq!(payloads(raw), vec![want]);
    assert!(!normalized.contains("  "), "归一化串不得出现连续空格");
}

#[test]
fn prefix_attached_wrappers_are_extracted() {
    // 前缀紧贴引号：`cmd /c"…"` 归一化后 `/cdel x.txt`。
    assert_eq!(payloads("cmd /c\"del x.txt\""), vec!["del x.txt"]);
    assert_eq!(payloads("cmd /k\"echo hi\""), vec!["echo hi"]);
    assert_eq!(
        payloads("C:\\Windows\\System32\\cmd.exe /c\"del x\""),
        vec!["del x"]
    );
    assert_eq!(
        payloads("powershell -Command\"Get-Date\""),
        vec!["get-date"]
    );
    assert_eq!(payloads("pwsh -c\"Get-Date\""), vec!["get-date"]);
    // 前缀表按长度降序：`-encodedcommand` 不被 `-e` 抢拆。
    assert_eq!(payloads("powershell -EncodedCommand AAAA"), vec!["aaaa"]);
}

#[test]
fn flagless_interpreter_calls_yield_no_payload() {
    // 无载荷旗标的解释器调用（脚本文件内容不可知，归 exec_unknown_policy）。
    for cmd in [
        "python script.py",
        "python -m venv env",
        "python3 -u script.py",
        "bash script.sh",
        "bash -x script.sh",
        "bash -e script.sh",
        "bash --login script.sh",
        "node --version",
        "node server.js",
        "node --experimental-foo server.js",
        "perl -v",
        "ruby -w x.rb",
        "powershell -NoProfile -File x.ps1",
        "cmd /q",
    ] {
        assert!(payloads(cmd).is_empty(), "`{cmd}` must yield no payload");
    }
}

#[test]
fn exact_flag_forms_unchanged() {
    // 旧行为不回归：精确 token 形态照旧拆段，载荷字节不变。
    assert_eq!(payloads("cmd /c foo bar"), vec!["foo bar"]);
    assert_eq!(payloads("python -c \"import os\""), vec!["import os"]);
    assert_eq!(payloads("node --eval \"1\""), vec!["1"]);
}

#[test]
fn chained_wrappers_yield_both_payloads() {
    // 链式包装：同一命令行里的两层包装都进扫描面（外层载荷含内层全文，
    // 内层载荷单独一条）。
    assert_eq!(
        payloads("bash -c \"python3 -Ic 'import os'\""),
        vec!["python3 -ic import os", "import os"]
    );
    // 空载荷不产出（`bash -c ''`）。
    assert!(payloads("bash -lc ''").is_empty());
    assert!(payloads("bash -c").is_empty());
}
