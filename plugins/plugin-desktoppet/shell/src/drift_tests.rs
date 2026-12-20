//! 契约 drift 测试——副本与宿主真相源的同步守卫。
//!
//! 两个副本两种守卫形态（各自先例同款）：
//! 1. `native_plugin.rs`（+ 其测试模块副本）：**逐字节相等**——契约文件
//!    自包含（类型 + schema 校验 + 测试），真相源在
//!    `crates/nemesis-plugin/src/native_plugin.rs`，漂移即 ABI/语义分叉。
//! 2. `host_services.rs`（仅结构定义副本，plugin-ui 先例）：**ABI 布局
//!    归一化比对**——宿主实现体（nemesis_http_pool/tokio 依赖面）不复制，
//!    同步单位是 `#[repr(C)]` 结构块（属性 + 字段序 + 字段类型），不是
//!    注释。教训（BUG-20261121-002）：无自动化守卫的手工同步纪律会静默
//!    失效。

/// 提取 `#[repr(C)] pub struct <name> { … }` 块并归一化：从结构体声明前
/// 最近的 `#[repr(C)]` 起，剥注释行/空行/行首尾空白后逐行收集，花括号
/// 配对取块尾。注释先剥再计数——doc 注释里的花括号不干扰配对。
fn abi_block(text: &str, struct_name: &str) -> String {
    let marker = format!("pub struct {} {{", struct_name);
    let decl_pos = text
        .find(&marker)
        .unwrap_or_else(|| panic!("缺结构体定义：{}", struct_name));
    let attr_pos = text[..decl_pos]
        .rfind("#[repr(C)]")
        .unwrap_or_else(|| panic!("{} 缺 #[repr(C)] 属性", struct_name));
    let lines: Vec<&str> = text[attr_pos..]
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .collect();
    let mut depth = 0usize;
    let mut end = None;
    for (i, line) in lines.iter().enumerate() {
        for b in line.bytes() {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        if end.is_some() {
            break;
        }
    }
    let end = end.unwrap_or_else(|| panic!("{} 结构块未闭合", struct_name));
    lines[..=end].join("\n")
}

#[test]
fn native_plugin_contract_copy_is_byte_identical() {
    let contract = include_str!("../../../../crates/nemesis-plugin/src/native_plugin.rs");
    let copy = include_str!("native_plugin.rs");
    assert_eq!(
        copy, contract,
        "契约副本漂移：以 crates/nemesis-plugin/src/native_plugin.rs 为真相源同步（cp 覆盖）"
    );
}

#[test]
fn native_plugin_tests_copy_is_byte_identical() {
    // 测试模块随契约文件一起复制（native_plugin.rs 尾部 #[cfg(test)] mod
    // tests; 引用）——副本在夹具里照常跑，等于契约测试双份执行。
    let contract_tests =
        include_str!("../../../../crates/nemesis-plugin/src/native_plugin/tests.rs");
    let copy_tests = include_str!("native_plugin/tests.rs");
    assert_eq!(
        copy_tests, contract_tests,
        "契约测试副本漂移：以 crates/nemesis-plugin/src/native_plugin/tests.rs 为真相源同步（cp 覆盖）"
    );
}

#[test]
fn host_services_abi_layout_matches_truth_source() {
    let mine = include_str!("host_services.rs");
    let host = include_str!("../../../../crates/nemesis-plugin/src/host_services.rs");
    assert_eq!(
        abi_block(mine, "HostServices"),
        abi_block(host, "HostServices"),
        "HostServices ABI 布局与宿主真相源漂移（字段序/类型/repr 属性）——修改必须双侧同步"
    );
}
