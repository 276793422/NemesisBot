//! —— vm_bridge.rs 的 WSL 自动路由伴生测试（零内联纪律）。
//!
//! 覆盖：UTF-16LE 解码三形态 / `--list` 解析 / 工具探测解析与分类 /
//! `/mnt` 路径翻译 / route 六态分类。真 spawn 探测只做环境无关断言
//! （落在四态之一——本机装没装 WSL、缺不缺工具都不该让测试红）。

use std::collections::BTreeMap;
use std::path::Path;

use super::vm_bridge::{
    ImageRouteState, WslProbe, WslState, base_content_identical, classify_image_route,
    classify_wsl_tools, decode_wsl_output, gate_stale_base_new, is_distro_manifest,
    parse_tool_probe, parse_wsl_distro_list, promote_staging, resolution_args, variant_args,
    windows_to_wsl_path,
};

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

fn tools_from(pairs: &[(&str, bool)]) -> BTreeMap<String, bool> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

#[test]
fn decode_wsl_output_with_bom_utf16le() {
    let raw = utf16le("Ubuntu-22.04\r\nDebian\r\n");
    assert_eq!(decode_wsl_output(&raw), "Ubuntu-22.04\r\nDebian\r\n");
}

#[test]
fn decode_wsl_output_bomless_utf16le_ascii() {
    // 旧版 wsl.exe 无 BOM 的 UTF-16LE 输出——靠奇数位 0 字节启发式认。
    let raw = utf16le("Ubuntu\r\n");
    assert_eq!(decode_wsl_output(&raw), "Ubuntu\r\n");
}

#[test]
fn decode_wsl_output_plain_utf8_passthrough() {
    let text = "qemu-img=yes\nfile=no\n";
    assert_eq!(decode_wsl_output(text.as_bytes()), text);
}

#[test]
fn distro_list_parses_names_and_skips_blanks() {
    assert_eq!(
        parse_wsl_distro_list("Ubuntu-22.04\r\ndebian-13\r\n\r\n"),
        vec!["Ubuntu-22.04".to_string(), "debian-13".to_string()]
    );
    assert!(parse_wsl_distro_list("").is_empty());
    assert!(parse_wsl_distro_list("\r\n  \n").is_empty());
}

#[test]
fn distro_manifest_rejects_error_message_shapes() {
    // 真清单：每行一个注册名（无空白）。
    let manifest = vec!["Ubuntu-22.04".to_string(), "debian-13".to_string()];
    assert!(is_distro_manifest(&manifest));
    // 空 = 非清单。
    assert!(!is_distro_manifest(&[]));
    // 本机实测形态：WSL 功能未启用时输出本地化错误消息（exit 仍为 0）
    // ——消息行含空白，与注册名判别。
    let msg = vec![
        "* 未安装用于 Linux 的 Windows 子系统。可通过运行 wsl.exe --install 进行安装。".to_string(),
    ];
    assert!(!is_distro_manifest(&msg));
    let msg_en = vec!["Windows Subsystem for Linux has no installed distributions.".to_string()];
    assert!(!is_distro_manifest(&msg_en));
}

#[test]
fn tool_probe_parses_yes_no_and_ignores_noise() {
    let tools =
        parse_tool_probe("qemu-img=yes\nfile=yes\ncurl=yes\nwget=no\napt-get=yes\n噪声行\n");
    assert_eq!(tools.get("qemu-img"), Some(&true));
    assert_eq!(tools.get("wget"), Some(&false));
    assert_eq!(tools.get("apt-get"), Some(&true));
    assert!(!tools.contains_key("噪声行"));
}

#[test]
fn classify_tools_all_present_means_ready() {
    let tools = tools_from(&[
        ("qemu-img", true),
        ("file", true),
        ("curl", true),
        ("wget", false),
        ("apt-get", true),
    ]);
    let (missing, has_apt) = classify_wsl_tools(&tools);
    assert!(missing.is_empty());
    assert!(has_apt);
}

#[test]
fn classify_tools_missing_qemu_img_and_file() {
    let tools = tools_from(&[("qemu-img", false), ("file", false), ("wget", true)]);
    let (missing, _) = classify_wsl_tools(&tools);
    // qemu-img 组 + file 各一条；下载器有 wget 满足不再报。
    assert_eq!(missing.len(), 2);
}

#[test]
fn classify_tools_missing_downloader_and_no_apt() {
    let tools = tools_from(&[("qemu-img", true), ("file", true)]);
    let (missing, has_apt) = classify_wsl_tools(&tools);
    assert_eq!(missing, vec!["curl 或 wget".to_string()]);
    assert!(!has_apt);
}

#[test]
fn wsl_path_translates_drive_letters() {
    assert_eq!(
        windows_to_wsl_path(Path::new("C:\\a\\b\\c.qcow2")).unwrap(),
        "/mnt/c/a/b/c.qcow2"
    );
    assert_eq!(
        windows_to_wsl_path(Path::new("D:/x/y")).unwrap(),
        "/mnt/d/x/y"
    );
    assert_eq!(
        windows_to_wsl_path(Path::new("c:\\root")).unwrap(),
        "/mnt/c/root"
    );
    // 盘符根（无子路径）不带尾分隔符。
    assert_eq!(windows_to_wsl_path(Path::new("C:\\")).unwrap(), "/mnt/c");
}

#[test]
fn wsl_path_rejects_unc_relative_and_empty() {
    assert!(windows_to_wsl_path(Path::new("\\\\server\\share\\x")).is_err());
    assert!(windows_to_wsl_path(Path::new("relative/path")).is_err());
    assert!(windows_to_wsl_path(Path::new("")).is_err());
}

#[test]
fn route_classify_all_branches() {
    let ready = WslProbe {
        state: WslState::Ready,
        missing: vec![],
        has_apt: true,
        reason: String::new(),
    };
    let no_distro = WslProbe {
        state: WslState::NoDistro,
        missing: vec![],
        has_apt: false,
        reason: String::new(),
    };
    let missing = WslProbe {
        state: WslState::MissingTools,
        missing: vec!["file".to_string()],
        has_apt: true,
        reason: String::new(),
    };
    let unavail = WslProbe {
        state: WslState::Unavailable,
        missing: vec![],
        has_apt: false,
        reason: "超时".to_string(),
    };

    // 脚本缺席优先于一切（含探针在场的 Windows 面）。
    assert_eq!(classify_image_route(false, None), ImageRouteState::NoScript);
    assert_eq!(
        classify_image_route(false, Some(&ready)),
        ImageRouteState::NoScript
    );
    // 非 Windows 探针缺席 = native。
    assert_eq!(classify_image_route(true, None), ImageRouteState::Native);
    assert_eq!(
        classify_image_route(true, Some(&ready)),
        ImageRouteState::WslReady
    );
    assert_eq!(
        classify_image_route(true, Some(&no_distro)),
        ImageRouteState::WslNoDistro
    );
    assert_eq!(
        classify_image_route(true, Some(&missing)),
        ImageRouteState::WslMissingTools
    );
    assert_eq!(
        classify_image_route(true, Some(&unavail)),
        ImageRouteState::WslUnavailable
    );
}

/// 真 spawn 探测落在四态之一（环境无关——WSL 装没装、缺不缺工具、
/// 甚至 wsl.exe 不在场，测试都不该红；只验「探针不 panic 且结论合法」）。
#[cfg(windows)]
#[test]
fn live_probe_lands_on_a_valid_state() {
    let probe = super::vm_bridge::wsl_spawn_probe();
    assert!(
        matches!(
            probe.state,
            WslState::Ready | WslState::NoDistro | WslState::MissingTools | WslState::Unavailable
        ),
        "probe state = {:?}",
        probe.state
    );
}

/// 镜像换装④臂收尾消息：恢复成功 = 诚实告知落点已恢复（不带手动命令）。
#[test]
fn promote_step4_failure_message_restore_ok() {
    let msg = super::vm_bridge::promote_step4_failure_message(
        Path::new("o:\\vm\\overlays\\a.qcow2"),
        Path::new("o:\\vm\\images\\base.qcow2"),
        None,
    );
    assert!(msg.contains("已自动恢复落点"), "msg = {msg}");
    assert!(msg.contains("该 overlay 可启动"), "msg = {msg}");
    assert!(!msg.contains("手动修复"), "msg = {msg}");
    assert!(msg.contains("重跑换装"), "msg = {msg}");
}

/// 镜像换装④臂收尾消息：恢复失败 = 带手动修复命令（rebase -u + 两路径
/// 在场）——修前文案「文件仍在场，手动转正」在 rename 后是空头指引
/// （base.new.qcow2 已转正不存在），回归锁：失败指引必须指向转正路径。
#[test]
fn promote_step4_failure_message_restore_failed_carries_manual_command() {
    let msg = super::vm_bridge::promote_step4_failure_message(
        Path::new("o:\\vm\\overlays\\a.qcow2"),
        Path::new("o:\\vm\\images\\base.qcow2"),
        Some("copy failed"),
    );
    assert!(msg.contains("落点自动恢复失败"), "msg = {msg}");
    assert!(msg.contains("手动修复"), "msg = {msg}");
    assert!(msg.contains("rebase -u"), "msg = {msg}");
    // 指引指向转正后的 canonical（在场），不是已不存在的 base.new.qcow2
    // （"base.new.qcow2" 不含子串 "base.qcow2"——该断言天然排除旧临时名）。
    assert!(msg.contains("o:\\vm\\images\\base.qcow2"), "msg = {msg}");
    assert!(msg.contains("o:\\vm\\overlays\\a.qcow2"), "msg = {msg}");
}

// ===========================================================================
// VM 资源查找链（三拍：资源内嵌 plugin_vm.dll 用时释放——
// 没有资源目录；released 根 = <workspace>/tools/vm/released/，布局与旧
// 资源目录同构。查找顺序 released 优先/开发回落的回归锁）。
// ===========================================================================
mod package_lookup {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::super::vm_bridge::{guest_bin_candidates_with, vm_image_script_path_with};

    /// 唯一临时 scratch 目录（按测试名 + pid 隔离，并行不互踩）。
    struct Scratch(PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("vm_bridge_pkg_lookup_{tag}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(&base).expect("mkdir scratch");
            Self(base)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn script_lookup_prefers_released_root_then_dev_fallback() {
        let scratch = Scratch::new("script");
        let released = scratch.path();
        let dev = scratch.path().join("dev").join("build-vm-image.sh");
        fs::create_dir_all(dev.parent().unwrap()).unwrap();
        // 开发形态脚本先物化（①b/② 的回落臂依赖它在场）。
        fs::write(&dev, b"#!/usr/bin/env bash\n").unwrap();

        // ① 释放态脚本在场 → 命中 released 路径（释放态优先）。
        let in_released = released.join("build-vm-image.sh");
        fs::write(&in_released, b"#!/usr/bin/env bash\n").unwrap();
        assert_eq!(
            vm_image_script_path_with(Some(released), &dev),
            Some(in_released.clone())
        );
        // ①b 无 released 根语义（released=None）→ 直接走开发回落。
        assert_eq!(vm_image_script_path_with(None, &dev), Some(dev.clone()));

        // ② 释放态缺席、开发形态在场 → 回落 dev 路径。
        fs::remove_file(&in_released).unwrap();
        assert_eq!(
            vm_image_script_path_with(Some(released), &dev),
            Some(dev.clone())
        );

        // ③ 双双缺席 → None（no_script 态的来源）。
        fs::remove_file(&dev).unwrap();
        assert_eq!(vm_image_script_path_with(Some(released), &dev), None);
        assert_eq!(vm_image_script_path_with(None, &dev), None);
    }

    #[test]
    fn guest_candidates_order_released_root_first_then_dev_target() {
        let scratch = Scratch::new("guest");
        let released = scratch.path();

        // ① 释放态候选在先：released/guest/<短arch>/（布局与 build-guest.sh
        //    的 bin/bin_guest/<短arch>/ 同构），开发形态候选垫后（target
        //    triple 形态）。
        assert_eq!(
            guest_bin_candidates_with(Some(released), "x86_64").unwrap(),
            vec![
                released.join("guest").join("x86_64").join("nemesis-guest"),
                PathBuf::from("target")
                    .join("x86_64-unknown-linux-musl")
                    .join("release")
                    .join("nemesis-guest"),
            ]
        );
        // ② aarch64 同构：短 arch 进 released 路径，triple 进 dev 路径。
        assert_eq!(
            guest_bin_candidates_with(Some(released), "aarch64").unwrap(),
            vec![
                released.join("guest").join("aarch64").join("nemesis-guest"),
                PathBuf::from("target")
                    .join("aarch64-unknown-linux-musl")
                    .join("release")
                    .join("nemesis-guest"),
            ]
        );
        // ③ 无 released 根语义 → 只剩开发形态候选。
        assert_eq!(
            guest_bin_candidates_with(None, "x86_64").unwrap(),
            vec![
                PathBuf::from("target")
                    .join("x86_64-unknown-linux-musl")
                    .join("release")
                    .join("nemesis-guest")
            ]
        );
    }

    #[test]
    fn guest_candidates_reject_unknown_arch() {
        let scratch = Scratch::new("arch");
        let err = guest_bin_candidates_with(Some(scratch.path()), "riscv64")
            .expect_err("非法 arch 必须 Err");
        assert!(err.contains("riscv64"), "err = {err}");
    }
}

// ---------------------------------------------------------------------------
// BUG-20261206-074：换装残留闸（promote_staging 覆盖 base.new 前的引用×
// 一致性决策）。回归锁 = 决策表四分支 + 字节一致性辅助（尺寸短路/内容
// 相等/内容不等/IO 失败）。
// ---------------------------------------------------------------------------

#[test]
fn gate_stale_base_new_unreferenced_always_passes() {
    // 未引用 = rebase 未开始即中断/部分写入残留 → 覆盖自愈，无论一致性。
    assert!(gate_stale_base_new(false, false).is_ok());
    assert!(gate_stale_base_new(false, true).is_ok());
}

#[test]
fn gate_stale_base_new_referenced_identical_passes() {
    // 同一 staging 产物重跑（GC warn 指引的恢复路线）→ 覆盖等价 no-op。
    assert!(gate_stale_base_new(true, true).is_ok());
}

#[test]
fn gate_stale_base_new_referenced_divergent_refuses() {
    let err = gate_stale_base_new(true, false).expect_err("引用在 + 字节不一致必须拒绝");
    assert!(err.contains("base.new.qcow2"), "err = {err}");
    assert!(err.contains("静默错配"), "err = {err}");
}

#[test]
fn base_content_identical_size_short_circuit_and_io_failure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = tmp.path().join("a.bin");
    let b = tmp.path().join("b.bin");
    let c = tmp.path().join("c.bin");

    // 尺寸不等 = 必不同（不进哈希）。
    std::fs::write(&a, vec![1u8; 128]).unwrap();
    std::fs::write(&b, vec![1u8; 64]).unwrap();
    assert!(!base_content_identical(&a, &b));

    // 尺寸相等 + 内容相等 → true。
    std::fs::write(&b, vec![1u8; 128]).unwrap();
    assert!(base_content_identical(&a, &b));

    // 尺寸相等 + 内容不同 → false。
    std::fs::write(&c, vec![2u8; 128]).unwrap();
    assert!(!base_content_identical(&a, &c));

    // 任一文件 IO 失败（缺失）→ false（拒绝方向）。
    assert!(!base_content_identical(&a, &tmp.path().join("missing.bin")));
}

/// BUG-20261218-035 回归锁：config `display_resolution` → 构建脚本
/// `--display-resolution` 参数组装（镜像构建期烧定 guest xinitrc xrandr）。
/// 接线断裂时 config 改值成静默 no-op（脚本恒落默认 1280x720），而
/// `vm.display.status` 探针照回显 config 现值——状态面与实况背离。
#[test]
fn resolution_args_carries_config_value_into_build_script() {
    // 非 config 默认值照传（用户改 1920x1080 必须进构建参数）。
    assert_eq!(
        resolution_args("1920x1080"),
        vec!["--display-resolution".to_string(), "1920x1080".to_string()]
    );
    // config serde 缺省值 1280x720 同样显式传（与脚本默认巧合相等不靠
    // 巧合维系——值链必须显式闭合）。
    assert_eq!(
        resolution_args("1280x720"),
        vec!["--display-resolution".to_string(), "1280x720".to_string()]
    );
    // 防御臂：空串 = 空（脚本默认兜底）。
    assert!(resolution_args("").is_empty());
    // 既有 variant_args 语义保持（同族参数组装面一起钉）。
    assert_eq!(
        variant_args("full"),
        vec!["--variant".to_string(), "desktop".to_string()]
    );
    assert!(variant_args("minimal").is_empty());
}

// ---------------------------------------------------------------------------
// BUG-20261223-041：promote 的存量 overlay 清单不可信时，换装必须先于一切
// 落盘动作中止。修复前清单 `unwrap_or_default()`：读不出 = 空 → 漏枚举的
// overlay 不 rebase，③ 换底后仍指 canonical 路径叠在新 base 上 = 静默损坏。
// ---------------------------------------------------------------------------

/// staging 布景：base.qcow2 + manifest.json。
fn staging_with_base(ws: &Path) -> std::path::PathBuf {
    let staging = ws.join("staging");
    std::fs::create_dir_all(&staging).expect("staging dir");
    std::fs::write(staging.join("base.qcow2"), b"NEW-BASE").expect("staging base");
    std::fs::write(staging.join("manifest.json"), b"{}").expect("staging manifest");
    staging
}

/// 清单不可信（overlays 根位点被普通文件占住 = 非 NotFound 的目录打开
/// 失败）：Err 带目录现场，images 目录分毫未动（旧 base 原字节、无
/// base.new、manifest 未拷入），staging 产物原位保留。
#[tokio::test]
async fn promote_staging_aborts_before_any_mutation_when_overlay_listing_untrusted() {
    use super::vm_runtime::{vm_images_root, vm_overlays_root};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path();
    let staging = staging_with_base(ws);
    let images = vm_images_root(ws);
    std::fs::create_dir_all(&images).expect("images dir");
    std::fs::write(images.join("base.qcow2"), b"OLD-BASE").expect("old base");
    std::fs::create_dir_all(vm_overlays_root(ws).parent().expect("parent")).expect("vm dir");
    std::fs::write(vm_overlays_root(ws), b"not a directory").expect("block overlays root");

    let err = promote_staging(ws, &staging, &ws.join("promote.log"))
        .await
        .expect_err("清单不可信必须中止换装");
    assert!(err.contains("不可信"), "err = {err}");
    assert!(
        err.contains(&vm_overlays_root(ws).display().to_string()),
        "错误必须带目录现场: {err}"
    );
    assert_eq!(
        std::fs::read(images.join("base.qcow2")).expect("old base"),
        b"OLD-BASE",
        "旧 base 原字节"
    );
    assert!(
        !images.join("base.new.qcow2").exists(),
        "中止必须先于 base.new 落盘"
    );
    assert!(
        !images.join("manifest.json").exists(),
        "中止必须先于 manifest 拷贝"
    );
    assert!(staging.join("base.qcow2").exists(), "staging 产物原位保留");
}

/// 对照：清单可信（overlays 根在场且为空）时换装照常走完——新 base 经
/// 临时名转正、manifest 就位（钉住清单前移不改变健康路径的结果形态）。
#[tokio::test]
async fn promote_staging_proceeds_on_trusted_empty_overlay_listing() {
    use super::vm_runtime::{vm_images_root, vm_overlays_root};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path();
    let staging = staging_with_base(ws);
    let images = vm_images_root(ws);
    std::fs::create_dir_all(&images).expect("images dir");
    std::fs::write(images.join("base.qcow2"), b"OLD-BASE").expect("old base");
    std::fs::create_dir_all(vm_overlays_root(ws)).expect("overlays dir");

    promote_staging(ws, &staging, &ws.join("promote.log"))
        .await
        .expect("清单可信 → 换装照常进行");
    assert_eq!(
        std::fs::read(images.join("base.qcow2")).expect("canonical base"),
        b"NEW-BASE",
        "新 base 转正"
    );
    assert!(
        !images.join("base.new.qcow2").exists(),
        "临时名已随转正消失"
    );
    assert_eq!(
        std::fs::read(images.join("manifest.json")).expect("manifest"),
        b"{}",
        "manifest 就位"
    );
}
