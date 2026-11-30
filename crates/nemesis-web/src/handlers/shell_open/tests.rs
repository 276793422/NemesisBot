//! shell_open 单测（纯函数面——spawn 臂与看门线程会真开窗口，对齐
//! agt_tests「spawn 臂不进单测」豁免纪律；前台看门决策逻辑是纯函数，
//! 直接钉住）。

// 全文件 Windows 门：被测 `win` 模块（shell_open.rs 内联）随
// target_os = "windows" 门——非 Windows 平台本文件整体编译为空模块，
// 否则 use super::win E0432（Linux 云端 ET 实录 2026-11-15）。
#![cfg(target_os = "windows")]

use super::win::pick_focus_target;

fn leaves(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// 看门决策：新出现的 CabinetWClass 窗口优先（本次开窗产物）。
#[test]
fn pick_focus_new_window_wins() {
    let before = vec![(100isize, "旧窗口".to_string())];
    let now = vec![
        (100isize, "旧窗口".to_string()),
        (200isize, "新建文件夹".to_string()),
    ];
    let ls = leaves(&["docs"]);
    assert_eq!(pick_focus_target(&before, &now, &ls, false), Some(200));
}

/// 看门决策：预算半程前不允许回落臂（explorer 慢启动窗口尚未出现时
/// 不误切到无关旧窗）。
#[test]
fn pick_focus_no_fallback_before_halfway() {
    let before = vec![(100isize, "别的目录".to_string())];
    let now = vec![(100isize, "别的目录".to_string())];
    let ls = leaves(&["docs"]);
    // 无新窗 + 未到回落时点 → None（继续轮询）。
    assert_eq!(pick_focus_target(&before, &now, &ls, false), None);
}

/// 看门决策回落臂：explorer 复用旧窗（无新窗出现）时，标题含目标候选名
/// 的已知窗被拉前台。
#[test]
fn pick_focus_fallback_matches_leaf_title() {
    let before = vec![
        (100isize, "别的目录".to_string()),
        (300isize, "myproj".to_string()),
    ];
    let now = vec![
        (100isize, "别的目录".to_string()),
        (300isize, "myproj".to_string()),
    ];
    let ls = leaves(&["myproj"]);
    // 未到回落时点：不切。
    assert_eq!(pick_focus_target(&before, &now, &ls, false), None);
    // 到点：复用窗命中。
    assert_eq!(pick_focus_target(&before, &now, &ls, true), Some(300));
}

/// 看门决策回落臂：reveal（选中文件）场景候选 = [文件叶名, 父目录名]，
/// 窗口标题（父目录名）经第二候选命中。
#[test]
fn pick_focus_fallback_parent_leaf_hits() {
    let before = vec![
        (100isize, "别的目录".to_string()),
        (300isize, "reports".to_string()),
    ];
    let now = vec![
        (100isize, "别的目录".to_string()),
        (300isize, "reports".to_string()),
    ];
    let ls = leaves(&["a.md", "reports"]);
    assert_eq!(pick_focus_target(&before, &now, &ls, true), Some(300));
}

/// 看门决策：候选全空禁用回落臂（根盘等无候选形态不误切）。
#[test]
fn pick_focus_empty_leaves_disable_fallback() {
    let before = vec![(100isize, "C:".to_string())];
    let now = vec![(100isize, "C:".to_string())];
    assert_eq!(pick_focus_target(&before, &now, &[], true), None);
}

/// 看门决策：回落臂候选不命中 = None（继续等/放弃），不误切无关窗。
#[test]
fn pick_focus_fallback_leaf_miss_returns_none() {
    let before = vec![(100isize, "别的目录".to_string())];
    let now = vec![(100isize, "别的目录".to_string())];
    let ls = leaves(&["docs"]);
    assert_eq!(pick_focus_target(&before, &now, &ls, true), None);
}

/// 看门决策：空集边界（第一次开 explorer，before 空、now 有新窗）。
#[test]
fn pick_focus_first_ever_window() {
    let now = vec![(42isize, "notes".to_string())];
    let ls = leaves(&["notes"]);
    assert_eq!(pick_focus_target(&[], &now, &ls, false), Some(42));
}

// ===== explorer 参数分隔符归一（2026-11-29 根修回归锁）=====================
//
// 根因实录：NEMESISBOT_HOME 传正斜杠值 → PathBuf::join 只在末尾追加 `\`
// → `C:/a/b\.nemesisbot` 混合形态 → explorer 命令行解析失败，静默回落开
// 「文档」/「主文件夹」而非目标目录（system.open_home_dir 用户实录；
// Rust fs API 全兼容所以数据面无恙，仅 GUI 弹窗出口炸）。

use super::{explorer_dir_arg, explorer_reveal_arg};
use std::path::PathBuf;

/// 混合分隔符（env 正斜杠 + join 反斜杠产物）归一成纯反斜杠。
#[test]
fn dir_arg_normalizes_mixed_separators() {
    let p = PathBuf::from(r"C:/AI/NemesisBot_Rust_2/tmp-goal-v4\.nemesisbot");
    assert_eq!(
        explorer_dir_arg(&p),
        r"C:\AI\NemesisBot_Rust_2\tmp-goal-v4\.nemesisbot"
    );
}

/// 纯正斜杠形态（projects.open_dir 注册表常见录入形态）同样归一。
#[test]
fn dir_arg_normalizes_forward_only() {
    let p = PathBuf::from("C:/work/my project");
    assert_eq!(explorer_dir_arg(&p), r"C:\work\my project");
}

/// 纯反斜杠（用户平时 ~ 展开 / --local cwd 形态）恒等不动。
#[test]
fn dir_arg_keeps_native_form() {
    let p = PathBuf::from(r"C:\Users\u\.nemesisbot");
    assert_eq!(explorer_dir_arg(&p), r"C:\Users\u\.nemesisbot");
}

/// reveal 参数：路径段归一，`/select,` 开关前缀原样保留（拼装在归一
/// 之后——若先归一会把开关误伤成 `\select,`）。
#[test]
fn reveal_arg_keeps_select_prefix_and_normalizes_path() {
    let p = PathBuf::from("C:/ws/reports/a.md");
    assert_eq!(explorer_reveal_arg(&p), r"/select,C:\ws\reports\a.md");
}

/// reveal 参数：已是纯反斜杠时恒等（开关 + 路径均不动）。
#[test]
fn reveal_arg_keeps_native_path_untouched() {
    let p = PathBuf::from(r"C:\ws\a.md");
    assert_eq!(explorer_reveal_arg(&p), r"/select,C:\ws\a.md");
}
