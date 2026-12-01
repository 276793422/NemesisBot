//! BUG-20261201-165 配套：matcher 三入口接共享编译缓存后的行为钉。
//!
//! 缓存机制本身（同实例命中 / 非法不缓存 / cap 清空）在实现侧
//! `nemesis-utils/src/regex_cache/tests.rs` 钉死；本模块只钉消费方语义：
//! 非法 pattern 三入口恒 false（原 `Err(_) => false` 保持）+ 冷/热两轮
//! 既有匹配语义完全一致（缓存上线不改变任何匹配结果）。

use super::*;

#[test]
fn invalid_pattern_entries_stay_false() {
    // 非法正则：每次诚实重试编译返回 None → 上层 false
    // （原 `Err(_) => false` 语义逐入口保持，且不毒化缓存）。
    assert!(!do_match("^((", "anything"));
    assert!(!match_command_pattern("git (*", "git status"));
    assert!(!match_domain_pattern("*.([com", "api.github.com"));
}

#[test]
fn warm_cache_preserves_match_semantics_end_to_end() {
    // 先冷后热两轮同断言：命中缓存路径的匹配语义与直编一致。
    // do_match 是裸内层匹配器（match_pattern 的「无分隔符补 ** 全局前缀」
    // 与路径归一在包装层，那里已有既有测试钉住），此处用例按裸语义给。
    let cases_path = [
        ("*.key", "test.key", true),
        ("dir/*.key", "dir/sub/test.key", false), // 单层 * 不跨层
        ("dir/**.key", "dir/a/b/c.key", true),    // ** 跨层
        ("file?.log", "fileX.log", false),        // 字面 ? 不当可选量词
    ];
    let cases_cmd = [
        ("git *", "git status", true),
        ("*sudo*", "sudo apt-get install", true),
        ("git *", "gitx status", false), // 命令头锚定
    ];
    let cases_domain = [
        ("*.github.com", "api.github.com", true),
        ("*.github.com", "a.b.github.com", false), // 单标签 * 不吃多级
        ("*.github.com", "github.com", false),
    ];
    for round in 0..2 {
        for (p, t, want) in cases_path {
            assert_eq!(do_match(p, t), want, "path r{round} {p} vs {t}");
        }
        for (p, t, want) in cases_cmd {
            assert_eq!(match_command_pattern(p, t), want, "cmd r{round} {p} vs {t}");
        }
        for (p, t, want) in cases_domain {
            assert_eq!(
                match_domain_pattern(p, t),
                want,
                "domain r{round} {p} vs {t}"
            );
        }
    }
}
