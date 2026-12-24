//! 契约 drift 测试——副本与宿主真相源的同步守卫。
//!
//! 三种守卫形态（各自先例同款）：
//! 1. `native_plugin.rs`（+ 其测试模块副本）：**逐字节相等**——契约文件
//!    自包含（类型 + schema 校验 + 测试），真相源在
//!    `crates/nemesis-plugin/src/native_plugin.rs`，漂移即 ABI/语义分叉。
//! 2. `host_services.rs`（仅结构定义副本，plugin-ui 先例）：**ABI 布局
//!    归一化比对**——宿主实现体（nemesis_http_pool/tokio 依赖面）不复制，
//!    同步单位是 `#[repr(C)]` 结构块（属性 + 字段序 + 字段类型），不是
//!    注释。教训（BUG-20261121-002）：无自动化守卫的手工同步纪律会静默
//!    失效。
//! 3. **测试文件声明完备性**（BUG-20261224-005）：工作区 src 树里每个
//!    `tests.rs` / `*_tests.rs` 必须被父模块 `mod` 声明——漏声明 = cargo
//!    test 静默不编译它（tools/tests.rs 38 个测试曾整文件蒸发而 CI 全绿）。

use std::path::{Path, PathBuf};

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

/// 递归收集目录下全部 `tests.rs` / `*_tests.rs`（条目显式排序——目录序是
/// 平台实现细节，错误信息必须稳定可读）
fn collect_test_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .collect::<Result<_, _>>()
        .expect("dir entry");
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            collect_test_files(&p, out);
        } else if p.extension().and_then(|x| x.to_str()) == Some("rs") {
            let stem = p.file_stem().and_then(|x| x.to_str()).unwrap_or("");
            if stem == "tests" || stem.ends_with("_tests") {
                out.push(p);
            }
        }
    }
}

/// 文件里是否声明了 `mod <name>;`（trim 后行尾匹配；注释行不算）
fn declares_mod(text: &str, name: &str) -> bool {
    let needle = format!("mod {name};");
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .any(|l| l.ends_with(&needle))
}

#[test]
fn every_test_file_is_declared_by_its_parent_module() {
    // BUG-20261224-005 守卫：tools/tests.rs 曾整文件漏声明（`mod tests;`
    // 缺席），cargo test 静默不编译它，CI 绿但 38 个测试从未跑过。规则：
    // 工作区三个 crate 的 src 树里，目录形态 `<dir>/tests.rs` 声明在旁邻
    // `<dir>.rs`（src 直下的 tests.rs 归 lib.rs）；`<x>_tests.rs` 声明在
    // `<x>.rs` 或 lib.rs（mod 名恒为完整文件干）。
    let shell_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    // 工作区根 = crate src 上两级（shell → crate 根 → workspace 根）
    let base = shell_src
        .parent()
        .and_then(Path::parent)
        .expect("workspace base");
    let mut test_files = Vec::new();
    for root in [
        shell_src.as_path(),
        &base.join("pet/src"),
        &base.join("proto/src"),
    ] {
        collect_test_files(root, &mut test_files);
    }
    // 阳性对照：扫描器坏了（路径错/树挪了）必须红，不许静默 0 命中装绿
    assert!(
        test_files.len() >= 15,
        "扫描到 {} 个测试文件——扫描器坏了",
        test_files.len()
    );
    let mut undeclared = Vec::new();
    for f in &test_files {
        let stem = f
            .file_stem()
            .expect("file stem")
            .to_string_lossy()
            .into_owned();
        let (mod_name, parents): (String, Vec<PathBuf>) = if stem == "tests" {
            let dir = f.parent().expect("parent dir");
            if dir.file_name().and_then(|x| x.to_str()) == Some("src") {
                ("tests".into(), vec![dir.join("lib.rs")])
            } else {
                let name = dir
                    .file_name()
                    .expect("dir name")
                    .to_string_lossy()
                    .into_owned();
                let src = dir.parent().expect("crate src");
                (
                    "tests".into(),
                    vec![src.join(format!("{name}.rs")), dir.join("mod.rs")],
                )
            }
        } else {
            let x = stem.strip_suffix("_tests").expect("ends with _tests");
            (
                stem.clone(),
                vec![
                    f.with_file_name(format!("{x}.rs")),
                    f.with_file_name("lib.rs"),
                ],
            )
        };
        let declared = parents
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .any(|text| declares_mod(&text, &mod_name));
        let parent_list = parents
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(" 或 ");
        if !declared {
            undeclared.push(format!(
                "{}（{} 缺 `mod {stem};`）",
                f.display(),
                parent_list
            ));
        }
    }
    assert!(
        undeclared.is_empty(),
        "存在从未被编译的测试文件（漏 `mod` 声明 = cargo test 静默跳过）：\n{}",
        undeclared.join("\n")
    );
}
