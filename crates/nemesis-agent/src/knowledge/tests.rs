//! knowledge 模块测试：重定向纯函数（命中/本地优先/非挂载/开关关/重叠）
//! + 声明注入（开关关=None/命中=声明/多层合并/full 模式/镜像 fallback）
//! + KnowledgeHandle 内容比对缓存与 fail-closed。

use super::*;
use nemesis_config::knowledge::{KnowledgePair, TIANGONG_LOAD_FULL, TIANGONG_LOAD_POINTER};
use std::path::{Path, PathBuf};

fn tmp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("nemesis_knowledge_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn pair(code_root: &str, info_root: &str, mode: &str) -> KnowledgePair {
    KnowledgePair {
        code_root: code_root.to_string(),
        info_root: info_root.to_string(),
        tiangong_load: mode.to_string(),
    }
}

// ---------- redirect_instruction_path ----------
// 2026-12-02「以知识库为主」语义：三件套读写均镜像为主（读：镜像缺席
// 回落本地；写：恒镜像），普通文件读侧本地优先（缺席走镜像）、写恒本地。
// R=Read / W=Write flavor。

#[test]
fn test_redirect_disabled_is_identity() {
    let cfg = KnowledgeConfig {
        enabled: false,
        pairs: vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    let p = Path::new("C:/code/src/AGENTS.md");
    assert_eq!(
        redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Read),
        p.to_path_buf()
    );
    assert_eq!(
        redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Write),
        p.to_path_buf()
    );
}

#[test]
fn test_redirect_write_three_files_hit_mirror() {
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    // 三件套写恒镜像（无盘上文件也改写——create-or-edit 纯词法）。
    for name in INSTRUCTION_FILE_NAMES {
        let p = PathBuf::from(format!("C:/code/src/{}", name));
        assert_eq!(
            redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Write),
            PathBuf::from(format!("C:/info/src/{}", name)),
            "三件套 {name} 写应恒镜像"
        );
    }
    // 普通文件写恒本地（不落镜像——源码「消失」防线）。
    let other = Path::new("C:/code/src/main.rs");
    assert_eq!(
        redirect_instruction_path(other, &cfg, KnowledgeRedirectFlavor::Write),
        other.to_path_buf()
    );
    // code_root 之外的三件套不动。
    let outside = Path::new("C:/elsewhere/AGENTS.md");
    assert_eq!(
        redirect_instruction_path(outside, &cfg, KnowledgeRedirectFlavor::Write),
        outside.to_path_buf()
    );
    assert_eq!(
        redirect_instruction_path(outside, &cfg, KnowledgeRedirectFlavor::Read),
        outside.to_path_buf()
    );
}

#[test]
fn test_redirect_read_three_files_needs_real_mirror_else_local_fallback() {
    // 读侧三件套镜像优先：镜像文件真实在场 → 镜像；镜像缺席 → 回落本地
    // （声明按「本地或镜像」打点，兜底防幻觉穿帮）。双 miss 返回本地
    // 路径 → 工具诚实 File not found。
    let dir = tmp_dir("redirect_read_three");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(code.join("src")).unwrap();
    std::fs::create_dir_all(info.join("src")).unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let p = code.join("src").join("TIANGONG.md");
    let mirror = info.join("src").join("TIANGONG.md");

    // 双 miss（盘上无任何文件）→ 本地路径（File not found 落本地，不泄
    // 镜像路径）。
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Read),
        p,
        "双 miss 应回落本地"
    );

    // 镜像在场 → 镜像（镜像优先，无视本地）。
    std::fs::write(&mirror, "mirror version").unwrap();
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Read),
        mirror,
        "镜像在场读应命中镜像"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_redirect_instruction_read_mirror_wins_over_local() {
    // 双 TIANGONG（本地 + 镜像都在场）读 → 镜像（「以知识库为主」核心
    // 翻转：v1 overlay 本地优先会静默遮蔽知识库主文件）。
    let dir = tmp_dir("redirect_both_win");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(code.join("AGENTS.md"), "local stale").unwrap();
    std::fs::write(info.join("AGENTS.md"), "mirror canonical").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let p = code.join("AGENTS.md");
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Read),
        info.join("AGENTS.md"),
        "本地+镜像双在场，读必须走镜像（以知识库为主）"
    );
    // 写同样恒镜像。
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Write),
        info.join("AGENTS.md")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_redirect_regular_file_read_local_first_then_mirror() {
    // 普通文件读：本地在场 → 本地（本地真实文件是权威）；本地缺席 +
    // 镜像在场 → 镜像（静默读出，本轮核心扩展）。
    let dir = tmp_dir("redirect_regular_read");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(code.join("docs")).unwrap();
    std::fs::create_dir_all(info.join("docs")).unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let p = code.join("docs").join("design.md");
    let mirror = info.join("docs").join("design.md");

    // 双 miss → 镜像路径（工具层诚实 File not found——「否则放弃」）。
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Read),
        mirror,
        "本地缺席应改写为镜像路径"
    );

    // 镜像在场 → 镜像。
    std::fs::write(&mirror, "mirror doc").unwrap();
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Read),
        mirror
    );

    // 本地也在场 → 本地优先（普通文件的本地真实文件是权威）。
    std::fs::write(&p, "local doc").unwrap();
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Read),
        p,
        "本地在场普通文件读应落本地"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_redirect_regular_file_write_never_mirrors() {
    // 普通文件写恒本地：镜像里同路径真实在场也不改写（写新源码文件不落
    // 镜像——「消失」防线）。
    let dir = tmp_dir("redirect_regular_write");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(code.join("src")).unwrap();
    std::fs::create_dir_all(info.join("src")).unwrap();
    std::fs::write(info.join("src").join("main.rs"), "mirror stale").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let p = code.join("src").join("main.rs");
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Write),
        p,
        "普通文件写必须恒本地"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_redirect_code_root_exact_layer() {
    // 父目录 == code_root（根层三件套）同样命中（写形态——读形态的
    // 存在性分支由 test_redirect_read_three_files_needs_real_mirror_else_local_fallback 钉）。
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    let p = Path::new("C:/code/TIANGONG.md");
    assert_eq!(
        redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Write),
        PathBuf::from("C:/info/TIANGONG.md")
    );
}

#[test]
fn test_redirect_relative_path_identity() {
    // 相对路径（无界形态可能残留）父目录不匹配绝对 code_root → 原样。
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    let p = Path::new("src/AGENTS.md");
    assert_eq!(
        redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Write),
        p.to_path_buf()
    );
    assert_eq!(
        redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Read),
        p.to_path_buf()
    );
}

#[test]
fn test_redirect_half_component_no_false_prefix() {
    // C:/a/bc 不是 C:/a/b 的子树（组件级前缀，防半截字符串误判）。
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair("C:/a/b", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    let p = Path::new("C:/a/bc/AGENTS.md");
    assert_eq!(
        redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Write),
        p.to_path_buf()
    );
}

#[test]
fn test_redirect_windows_case_insensitive_subtree() {
    // Windows 子树匹配大小写不敏感（仅 cfg!(windows) 生效；其余平台
    // 敏感——断言按平台分叉）。
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair("C:/Code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    let p = Path::new("C:/code/src/CLAUDE.md");
    if cfg!(windows) {
        assert_eq!(
            redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Write),
            PathBuf::from("C:/info/src/CLAUDE.md")
        );
    } else {
        assert_eq!(
            redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Write),
            p.to_path_buf()
        );
    }
}

#[test]
fn test_redirect_windows_case_variant_trio_name_normalized() {
    // BUG-20261202-029：三件套**文件名** case 变体在 Windows（NTFS 大小写
    // 不敏感 FS）与规范拼写是同一物理文件——必须与子树判定同平台语义归一
    // 落三件套臂（镜像优先/写恒镜像），不得落普通文件臂读旧副本/写穿本地
    // 遮蔽。其余平台保持精确（变体=真实不同的文件，普通文件臂）。
    let dir = tmp_dir("redirect_case_variant");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(code.join("AGENTS.md"), "local stale").unwrap();
    std::fs::write(info.join("AGENTS.md"), "mirror canonical").unwrap();
    std::fs::write(code.join("README.md"), "readme local").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let variant = code.join("agents.md"); // 小写变体
    if cfg!(windows) {
        // 读：镜像优先（修复前落普通文件臂 → 本地在场读旧副本——本案危害）。
        assert_eq!(
            redirect_instruction_path(&variant, &cfg, KnowledgeRedirectFlavor::Read),
            info.join("AGENTS.md"),
            "case 变体读必须镜像优先（三件套臂，镜像 join 规范拼写）"
        );
        // 写：恒镜像（修复前落普通文件臂写本地——NTFS 上物理覆盖被遮蔽副本）。
        assert_eq!(
            redirect_instruction_path(&variant, &cfg, KnowledgeRedirectFlavor::Write),
            info.join("AGENTS.md")
        );
        // 镜像缺席回落本地（三件套读兜底语义跨 case 变体不变）。
        std::fs::remove_file(info.join("AGENTS.md")).unwrap();
        assert_eq!(
            redirect_instruction_path(&variant, &cfg, KnowledgeRedirectFlavor::Read),
            variant,
            "镜像缺席回落本地路径（按入参原样）"
        );
        // 非三件套 case 变体不受影响：普通文件臂本地优先（NTFS 同文件）、
        // 写恒本地。
        let readme_variant = code.join("readme.md");
        assert_eq!(
            redirect_instruction_path(&readme_variant, &cfg, KnowledgeRedirectFlavor::Read),
            readme_variant,
            "普通文件变体仍本地优先"
        );
        assert_eq!(
            redirect_instruction_path(&readme_variant, &cfg, KnowledgeRedirectFlavor::Write),
            readme_variant,
            "普通文件写恒本地"
        );
    } else {
        // 非 Windows：变体是真实不同的文件名——精确匹配不变，本地缺席走
        // 镜像找同名小写文件（找不到=工具诚实 File not found）。
        assert_eq!(
            redirect_instruction_path(&variant, &cfg, KnowledgeRedirectFlavor::Read),
            info.join("agents.md")
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_redirect_dotdot_components_lexically_normalized() {
    // 第五轮横扫 2026-11-27：LLM 入参带 `..`/`.` 组件（如
    // `proj/src/../TIANGONG.md`）→ 镜像路径词法折叠（不含 `..` 落地）。
    // 未归一时 checkpoint 的 safe_path 拒含 `..` 路径 → 快照读 None →
    // rewind 把声明当「不存在」走删除臂，会误删已有镜像文件；归一后
    // 声明路径即真实路径，快照/恢复/指纹全链对齐。
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    let p = Path::new("C:/code/src/../TIANGONG.md");
    assert_eq!(
        redirect_instruction_path(p, &cfg, KnowledgeRedirectFlavor::Write),
        PathBuf::from("C:/info/TIANGONG.md"),
        "`..` 组件应折叠"
    );
    let p2 = Path::new("C:/code/./src/AGENTS.md");
    assert_eq!(
        redirect_instruction_path(p2, &cfg, KnowledgeRedirectFlavor::Write),
        PathBuf::from("C:/info/src/AGENTS.md"),
        "`.` 组件应剔除"
    );
    // BUG-20261127-047：净 `..` 越出 code 子树的形态（真实落点 `C:/x`，
    // 不在挂载子树内）——修复后 parent 先归一再匹配，归一落点（Windows
    // `C:/..` / Linux `..`）均不含 code 组件 → 不命中 → 透传。原断言
    // 产出越出 info_root 的镜像（Windows `C:/../x/TIANGONG.md`），恰是
    // 本 BUG 的逃逸形态；子树外路径本就不该重定向，两平台统一透传，
    // 不再有平台分叉断言。
    let p3 = Path::new("C:/code/../../x/TIANGONG.md");
    assert_eq!(
        redirect_instruction_path(p3, &cfg, KnowledgeRedirectFlavor::Write),
        p3.to_path_buf()
    );
}

#[test]
fn test_redirect_dotdot_net_escape_out_of_subtree_passthrough() {
    // BUG-20261127-047 红证：裸组件前缀匹配不折 `..`——净 `..` 超出后缀
    // 深度的路径**真实落点在 code 子树外**，仍误命中 → 镜像 rel 含越根
    // `..`，归一后落点越出 info_root。链路语义：围栏前臂（绝对入参）
    // 的越界产物靠围栏 backstop 兜底；围栏后臂（相对入参围栏放行后二次
    // 重定向）输出无人复检 → 写/读落在 info_root 之外。修复 = parent 先
    // 词法归一再做子树判定：归一后落点出子树 → 不命中 → 透传真实路径
    // （overlay 语义：子树外本来就不该重定向）。
    let dir = tmp_dir("redirect_escape");
    let code = dir.join("code");
    let info = dir.join("info");
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    // 形态一：code_root 根下两级净 `..` ×3——真实落点 dir/AGENTS.md
    // （code 子树外）。修复前镜像归一后落 dir/AGENTS.md（越出 info_root）。
    let p = code.join("a/b/../../../AGENTS.md");
    assert_eq!(
        redirect_instruction_path(&p, &cfg, KnowledgeRedirectFlavor::Write),
        p,
        "越子树形态应透传"
    );

    // 形态二（设计常态）：code_root 挂更深的「工作区」子树内——真实落点
    // dir/ws/AGENTS.md 在边界内（若挂围栏照常放行）、在 code 子树外。
    // 修复前镜像落 dir/AGENTS.md（越出 info_root = dir/kb）。
    let cfg2 = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &dir.join("ws/proj").to_string_lossy(),
            &dir.join("kb").to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let p2 = dir.join("ws/proj/a/b/../../../AGENTS.md");
    assert_eq!(
        redirect_instruction_path(&p2, &cfg2, KnowledgeRedirectFlavor::Write),
        p2,
        "越子树形态应透传"
    );

    // 非回归（合法形态行为不变）：`..` 折叠后仍落子树内 → 照常重定向，
    // 镜像不含 `..` 且恒在 info_root 内（写形态纯词法改写，不赌盘上
    // 文件存在性）。
    let p3 = code.join("src/a/../AGENTS.md"); // 真实落点 code/src/AGENTS.md（子树内）
    assert_eq!(
        redirect_instruction_path(&p3, &cfg, KnowledgeRedirectFlavor::Write),
        info.join("src/AGENTS.md")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_maybe_redirect_none_handle_identity() {
    let p = Path::new("C:/code/AGENTS.md");
    assert_eq!(
        maybe_redirect_path(p, None, KnowledgeRedirectFlavor::Write),
        p.to_path_buf()
    );
    assert_eq!(
        maybe_redirect_path(p, None, KnowledgeRedirectFlavor::Read),
        p.to_path_buf()
    );
}

// ---------- knowledge_decl_section ----------
// 层锚定 = 各 pair code_root 侧项目层级（2026-11-26 UAT 修正——初版锚
// workspace root 在主对话形态永不命中）。fixture 一律构造 code_root
// 目录（本地/镜像命中都在它上面裁决）。

#[test]
fn test_decl_disabled_is_none() {
    let code = tmp_dir("decl_disabled");
    std::fs::write(code.join("TIANGONG.md"), "x").unwrap();
    let cfg = KnowledgeConfig::default();
    assert!(knowledge_decl_section(&cfg).is_none());
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
fn test_decl_pointer_root_hit() {
    // 本地（code_root 根层）TIANGONG 在场 → pointer 声明（存在性扫描
    // 的本地命中臂——存在性判定本地/镜像任一在场即打，无序）。
    let code = tmp_dir("decl_root");
    std::fs::write(code.join("TIANGONG.md"), "x").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            "C:/unused_info",
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.starts_with("# 天工"), "{section}");
    assert!(section.contains("本项目存在天工引导文件 TIANGONG.md"));
    assert!(section.contains("若有需求可读"));
    // 单层命中无括注。
    assert!(!section.contains("存在层级"), "{section}");
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
fn test_decl_no_pairs_is_none() {
    // 无挂载 pair = 无层集合 = 段缺席（fail-closed 同族）。
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![],
        tiangong: None,
    };
    assert!(knowledge_decl_section(&cfg).is_none());
}

#[test]
fn test_decl_no_hit_is_none() {
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    assert!(knowledge_decl_section(&cfg).is_none());
}

#[test]
fn test_decl_multi_layer_merged_with_annotation() {
    // 本地根层 + src 子层双命中 → 一条声明 + 括注层级。
    let code = tmp_dir("decl_multi");
    std::fs::write(code.join("TIANGONG.md"), "root").unwrap();
    std::fs::create_dir_all(code.join("src")).unwrap();
    std::fs::write(code.join("src").join("TIANGONG.md"), "sub").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            "C:/unused_info",
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert_eq!(section.matches("# 天工").count(), 1, "{section}");
    assert!(section.contains("存在层级：根目录、src"), "{section}");
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
fn test_decl_mirror_fallback_hit() {
    // 主对话真实形态：code_root 与「workspace」完全分离（本 fixture 里
    // workspace 根本不存在——函数已不接 ws_root）。本地无 TIANGONG；
    // 镜像 src 子层有 → 单子层命中（第五轮横扫 2026-11-27：括注如实
    // 列举命中层——旧实现单子层命中无任何位置线索，LLM 只能盲试）。
    let dir = tmp_dir("decl_mirror");
    let info = dir.join("info");
    std::fs::create_dir_all(info.join("src")).unwrap();
    std::fs::write(info.join("src").join("TIANGONG.md"), "mirror").unwrap();
    let code = dir.join("code");
    std::fs::create_dir_all(code.join("src")).unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.starts_with("# 天工"), "{section}");
    assert!(section.contains("存在层级：src"), "{section}");
    assert!(
        !section.contains("根目录"),
        "根层未命中不得谎报根目录: {section}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_pointer_annotation_root_miss_subdirs_only() {
    // 根层未命中 + 两个子层命中 → 括注只列子层（旧实现无条件以「根目录」
    // 开头——括注谎报根目录，LLM 按声明去根层读 File not found）。
    let dir = tmp_dir("decl_root_miss");
    let info = dir.join("info");
    for sub in ["docs", "src"] {
        std::fs::create_dir_all(info.join(sub)).unwrap();
        std::fs::write(info.join(sub).join("TIANGONG.md"), "mirror").unwrap();
    }
    let code = dir.join("code");
    for sub in ["docs", "src"] {
        std::fs::create_dir_all(code.join(sub)).unwrap();
    }
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.contains("存在层级：docs、src"), "{section}");
    assert!(
        !section.contains("根目录"),
        "根层未命中不得出现在括注: {section}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_root_layer_key_subdir_collision_not_root_only() {
    // 第七轮横扫 2026-11-27（第十一处）：根层合并键原为中文字面「根目录」
    // ——用户 code_root 下恰有同名子目录且只有它命中时两层合并 →
    // root_only 假命中零括注（LLM 以为根层有 TIANGONG 直奔根层 File not
    // found——第五轮括注如实化修掉的行为从合并键绕回来）。修复 = 根层
    // 哨兵键（空串，子目录名永不为空）。期望：括注照实出现（子目录层
    // 独立命中，不再被吞进根层假命中）。
    let dir = tmp_dir("decl_root_key_collision");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(code.join("根目录")).unwrap();
    std::fs::create_dir_all(info.join("根目录")).unwrap();
    std::fs::write(info.join("根目录").join("TIANGONG.md"), "mirror").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.starts_with("# 天工"), "{section}");
    assert!(
        section.contains("存在层级：根目录"),
        "子目录「根目录」命中必须给括注（不得被根层合并键吞成假 root_only）: {section}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_root_layer_key_dedup_display_names() {
    // 哨兵修复的显示名去重臂：根层与同名子目录「根目录」都命中 →
    // 两层显示名相同 → 去重后括注只出现一次「根目录」（重复字样无
    // 信息量；LLM 根层未读到按名探索子目录）。
    let dir = tmp_dir("decl_root_key_dedup");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(code.join("根目录")).unwrap();
    std::fs::write(code.join("TIANGONG.md"), "local root").unwrap();
    std::fs::create_dir_all(info.join("根目录")).unwrap();
    std::fs::write(info.join("根目录").join("TIANGONG.md"), "mirror").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.contains("存在层级：根目录"), "{section}");
    assert_eq!(
        section.matches("存在层级：根目录").count(),
        1,
        "同名层显示去重: {section}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_pointer_root_only_hit_no_annotation() {
    // 根层唯一命中 = 最常见形态 → 声明零附加字节（既有口径保持）。
    let code = tmp_dir("decl_root_only");
    std::fs::write(code.join("TIANGONG.md"), "root").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            "C:/unused_info",
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.starts_with("# 天工"), "{section}");
    assert!(!section.contains("存在层级"), "{section}");
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
fn test_decl_mirror_root_and_sub_hit() {
    // 分离形态根层 + 子层镜像双命中 → 两层合并括注（初版此形态只在
    // ws_root==code_root 下可达——恰是 v1 不支持的项目会话形态；层锚
    // 改 code_root 后成为主对话可达的真实形态）。
    let dir = tmp_dir("decl_mirror_root_eq");
    let info = dir.join("info");
    std::fs::create_dir_all(info.join("src")).unwrap();
    std::fs::write(info.join("TIANGONG.md"), "root mirror").unwrap();
    std::fs::write(info.join("src").join("TIANGONG.md"), "sub mirror").unwrap();
    let code = dir.join("code");
    std::fs::create_dir_all(code.join("src")).unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.contains("存在层级：根目录、src"), "{section}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_full_mode_injects_content_with_path() {
    // full 本地臂：code_root 根层本地 TIANGONG + pair full → 全文注入。
    let code = tmp_dir("decl_full");
    std::fs::write(code.join("TIANGONG.md"), "# 地图\n层级一。").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            "C:/unused_info",
            TIANGONG_LOAD_FULL,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.contains("全文注入，full 模式"), "{section}");
    assert!(section.contains("生效文件："), "{section}");
    assert!(section.contains("# 地图"), "{section}");
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
fn test_decl_full_mode_oversize_degrades_to_pointer() {
    // 第九轮横扫 2026-11-27（第十三处）：full 模式体积护栏——超过
    // `TIANGONG_FULL_MAX_BYTES` 的根层 TIANGONG 不得全文注入（每轮全文
    // 进上下文 → provider 请求超限 → 会话不可用），诚实降级 pointer 声明
    // （LLM 仍按声明自己去读，功能降级不炸会话）。
    let code = tmp_dir("decl_full_oversize");
    let big = "# 超大地图\n".to_string() + &"x".repeat(TIANGONG_FULL_MAX_BYTES);
    std::fs::write(code.join("TIANGONG.md"), &big).unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            "C:/unused_info",
            TIANGONG_LOAD_FULL,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(
        !section.contains("全文注入"),
        "超限文件不得全文注入: {} bytes",
        big.len()
    );
    assert!(
        section.starts_with("# 天工"),
        "降级 pointer 声明: {section}"
    );
    assert!(
        !section.contains("超大地图"),
        "全文内容不得泄漏进声明: {section}"
    );

    // 边界内（恰好等于上限）照常全文注入。
    let edge =
        "# 边界地图\n".to_string() + &"x".repeat(TIANGONG_FULL_MAX_BYTES - "# 边界地图\n".len());
    std::fs::write(code.join("TIANGONG.md"), &edge).unwrap();
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(
        section.contains("全文注入，full 模式"),
        "恰好等于上限照常全文注入: {} bytes",
        edge.len()
    );
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
fn test_full_section_read_backstop_oversize_degrades() {
    // 第十轮横扫 2026-11-27（第十四处 C 臂）：metadata 预检与 read 之间的
    // 替换竞窗（维护者恰好在此间保存超大文件——预检放行但内容已超限）无法
    // 确定性复现，回检谓词抽纯函数直测：超限内容降级 pointer、恰等于上限
    // 照常全文注入（与 metadata 预检臂同一谓词同一边界）。
    let path = PathBuf::from("TIANGONG.md");
    let oversize = "# 超大地图\n".to_string() + &"x".repeat(TIANGONG_FULL_MAX_BYTES);
    assert_eq!(
        render_full_section_guarded(&path, &oversize, "P"),
        Some("P".to_string()),
        "读后回检：超限内容降级 pointer 声明"
    );
    let head = "# 地图\n";
    let edge = format!("{head}{}", "x".repeat(TIANGONG_FULL_MAX_BYTES - head.len()));
    let out = render_full_section_guarded(&path, &edge, "P").unwrap();
    assert!(
        out.contains("全文注入，full 模式"),
        "读后回检边界：恰等于上限照常全文注入"
    );
    assert!(out.contains(&edge), "边界内容完整保留: {}", out.len());
}

#[test]
fn test_decl_full_mode_scoped_to_source_pair_not_any() {
    // 第六轮横扫 2026-11-27（第九处）：full 判定锚定**生效来源 pair**
    // ——pair0 pointer（本地根层 TIANGONG 在场）+ pair1 full（无根层
    // 生效文件）→ 循环第一命中 pair0、本地来源归属 pair0 → pointer
    // 声明。原实现本地臂 `any(pair full)` 会让 pair0 的本地文件被
    // pair1 的 full 配置误全文注入（pointer 意图违背 + 无谓 token）。
    let dir = tmp_dir("decl_full_scope");
    let code_a = dir.join("code_a");
    let code_b = dir.join("code_b");
    let info_b = dir.join("info_b");
    std::fs::create_dir_all(&code_a).unwrap();
    std::fs::create_dir_all(&code_b).unwrap();
    std::fs::create_dir_all(&info_b).unwrap();
    // pair0 本地根层文件；pair1 镜像侧只放子层（根层无生效文件）。
    std::fs::write(code_a.join("TIANGONG.md"), "# A 本地").unwrap();
    std::fs::create_dir_all(info_b.join("src")).unwrap();
    std::fs::write(info_b.join("src").join("TIANGONG.md"), "b sub").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            pair(
                &code_a.to_string_lossy(),
                "Z:/unused_a",
                TIANGONG_LOAD_POINTER,
            ),
            pair(
                &code_b.to_string_lossy(),
                &info_b.to_string_lossy(),
                TIANGONG_LOAD_FULL,
            ),
        ],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.starts_with("# 天工"), "{section}");
    assert!(
        !section.contains("全文注入"),
        "pair0 是 pointer，不得被 pair1 的 full 配置误全文注入: {section}"
    );
    assert!(!section.contains("# A 本地"), "{section}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_full_requires_pair_mode_pointer_stays_pointer() {
    // 本地 TIANGONG 在场但 pair 是 pointer → 只注入存在声明。
    let code = tmp_dir("decl_full_off");
    std::fs::write(code.join("TIANGONG.md"), "# 地图").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            "C:/ui",
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.starts_with("# 天工"));
    assert!(!section.contains("全文注入"), "{section}");
    let _ = std::fs::remove_dir_all(&code);
}

#[test]
fn test_decl_full_mirror_source_uses_pair_mode() {
    // full 镜像臂：全文来自 info_root，生效路径 = 镜像路径。
    let dir = tmp_dir("decl_full_mirror");
    let info = dir.join("info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("TIANGONG.md"), "# 镜像全文").unwrap();
    let code = dir.join("code");
    std::fs::create_dir_all(&code).unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_FULL,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.contains("全文注入"), "{section}");
    assert!(section.contains("# 镜像全文"), "{section}");
    assert!(section.contains(&info.join("TIANGONG.md").to_string_lossy().to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_full_mode_prefers_mirror_when_both_exist() {
    // 2026-12-02「以知识库为主」：双 TIANGONG（本地 + 镜像根层都在场）
    // full 模式必须注入**镜像版**（v1 overlay 本地优先会把本地旧副本
    // 注进上下文——知识库开了等于白开，主从裁决翻转）。
    let dir = tmp_dir("decl_full_both");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(code.join("TIANGONG.md"), "# 本地旧版").unwrap();
    std::fs::write(info.join("TIANGONG.md"), "# 镜像新版").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_FULL,
        )],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.contains("# 镜像新版"), "{section}");
    assert!(
        !section.contains("# 本地旧版"),
        "本地旧版不得注入: {section}"
    );
    assert!(
        section.contains(&info.join("TIANGONG.md").to_string_lossy().to_string()),
        "生效文件应为镜像路径: {section}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_multi_pair_same_name_layer_dedup() {
    // 多 pair 同名子目录层（各自镜像各有一份）→ 层合并判定：任意 pair
    // 命中即命中；括注一条（「根目录、src」），同名根层不重复出现。
    let dir = tmp_dir("decl_multi_pair");
    let code_a = dir.join("code_a");
    let code_b = dir.join("code_b");
    let info_a = dir.join("info_a");
    let info_b = dir.join("info_b");
    for d in [&code_a, &code_b] {
        std::fs::create_dir_all(d.join("src")).unwrap();
    }
    std::fs::create_dir_all(&info_b).unwrap();
    std::fs::create_dir_all(info_b.join("src")).unwrap();
    std::fs::write(info_b.join("TIANGONG.md"), "b root").unwrap();
    std::fs::write(info_b.join("src").join("TIANGONG.md"), "b mirror").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![
            pair(
                &code_a.to_string_lossy(),
                &info_a.to_string_lossy(),
                TIANGONG_LOAD_POINTER,
            ),
            pair(
                &code_b.to_string_lossy(),
                &info_b.to_string_lossy(),
                TIANGONG_LOAD_POINTER,
            ),
        ],
        tiangong: None,
    };
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.starts_with("# 天工"), "{section}");
    // 合并括注一条；同名根层去重后 parts 只出现一次「根目录」。
    assert!(section.contains("存在层级：根目录、src"), "{section}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- KnowledgeHandle ----------

#[test]
fn test_handle_missing_config_fail_closed() {
    let h = KnowledgeHandle::new(PathBuf::from("Z:/nonexistent/config.knowledge.json"));
    assert!(!h.get().enabled);
}

#[test]
fn test_handle_text_cache_rereads_on_change() {
    let dir = tmp_dir("handle_text_cache");
    let path = dir.join("config.knowledge.json");
    std::fs::write(
        &path,
        r#"{"enabled":false,"pairs":[{"code_root":"C:/a","info_root":"C:/b","tiangong_load":"pointer"}]}"#,
    )
    .unwrap();
    let h = KnowledgeHandle::new(path.clone());
    assert!(!h.get().enabled, "初始关闭");

    // 改配置 → 下次 get 重读（内容比对，不赌 mtime——sleep 赌粒度形态撤除）。
    std::fs::write(
        &path,
        r#"{"enabled":true,"pairs":[{"code_root":"C:/a","info_root":"C:/b","tiangong_load":"pointer"}]}"#,
    )
    .unwrap();
    assert!(h.get().enabled, "内容变化后重读");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 把 mtime 钉回指定值（内容不动）——确定性复现 Windows 毫秒级粒度下
/// 「同刻改写」形态（BUG-20261104-359 族 CI 实证）。
fn pin_mtime(path: &Path, t: std::time::SystemTime) {
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(t))
        .unwrap();
}

/// BUG-20261229-003 回归钉（BUG-20261104-359 族）：同刻改写（mtime 钉回
/// 旧值）也必须重读——内容比对不赌钟。旧 mtime 等值缓存在此永久返回旧配置。
#[test]
fn test_handle_same_tick_rewrite_reloads() {
    let dir = tmp_dir("handle_same_tick");
    let path = dir.join("config.knowledge.json");
    std::fs::write(&path, r#"{"enabled":false,"pairs":[]}"#).unwrap();
    let h = KnowledgeHandle::new(path.clone());
    assert!(!h.get().enabled);
    let old_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    // 同刻改写：enabled 翻转，mtime 钉回旧值 → get 必须读到新配置。
    std::fs::write(&path, r#"{"enabled":true,"pairs":[]}"#).unwrap();
    pin_mtime(&path, old_mtime);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        old_mtime,
        "前置：mtime 已钉回旧值"
    );
    assert!(h.get().enabled, "同刻改写也必须重读（内容比对不赌钟）");

    // 同内容重读 → 缓存命中（Arc 同一）。
    let first = h.get();
    let second = h.get();
    assert!(Arc::ptr_eq(&first, &second), "内容未变应命中缓存");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_handle_caches_unchanged_content() {
    let dir = tmp_dir("handle_cache");
    let path = dir.join("config.knowledge.json");
    std::fs::write(&path, r#"{"enabled":true,"pairs":[]}"#).unwrap();
    let h = KnowledgeHandle::new(path.clone());
    let first = h.get();
    let second = h.get();
    assert!(Arc::ptr_eq(&first, &second), "内容未变应命中缓存");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- is_instruction_file_name ----------

#[test]
fn test_is_instruction_file_name() {
    assert!(is_instruction_file_name("AGENTS.md"));
    assert!(is_instruction_file_name("CLAUDE.md"));
    assert!(is_instruction_file_name("TIANGONG.md"));
    assert!(!is_instruction_file_name("agents.md"));
    assert!(!is_instruction_file_name("README.md"));
    assert!(!is_instruction_file_name("main.rs"));
}

// ---------- fence_roots（第四轮横扫下沉的单一真相源） ----------

#[test]
fn test_fence_roots_disabled_is_empty() {
    let dir = tmp_dir("fence_disabled");
    let path = dir.join("config.knowledge.json");
    std::fs::write(&path, r#"{"enabled":false,"pairs":[{"code_root":"D:/a","info_root":"D:/b","tiangong_load":"pointer"}]}"#).unwrap();
    let h = KnowledgeHandle::new(path);
    assert!(
        h.fence_roots().is_empty(),
        "开关关 = 空集（功能不存在零放行）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_fence_roots_enabled_sorted_dedup_both_sides() {
    let dir = tmp_dir("fence_enabled");
    let path = dir.join("config.knowledge.json");
    // 乱序 + 多对共享目录（D:/shared 两侧重复出现）→ 排序去重双根
    std::fs::write(
        &path,
        r#"{"enabled":true,"pairs":[
            {"code_root":"D:/z/proj","info_root":"D:/a/info","tiangong_load":"pointer"},
            {"code_root":"D:/shared","info_root":"D:/shared","tiangong_load":"pointer"}]}"#,
    )
    .unwrap();
    let h = KnowledgeHandle::new(path);
    let roots = h.fence_roots();
    // 第五轮横扫 2026-11-27：Windows 上根经 normalize_root_separators
    // 归一为反斜杠（Sandboxie ini 字面前缀匹配纪律），期望值分平台。
    let expected: Vec<PathBuf> = ["D:/a/info", "D:/shared", "D:/z/proj"]
        .iter()
        .map(|s| {
            PathBuf::from(if cfg!(windows) {
                s.replace('/', "\\")
            } else {
                (*s).to_string()
            })
        })
        .collect();
    assert_eq!(
        roots, expected,
        "双根排序去重（防 read_dir 顺序语义 + 共享目录重复放行）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(windows)]
fn test_fence_roots_windows_forward_slash_normalized() {
    // 第五轮横扫 2026-11-27：用户 JSON 配置正斜杠形态（前端占位示例即
    // 此形态）→ fence_roots 输出反斜杠（OpenFilePath 字面前缀匹配纪律
    // ——混合分隔符行匹配语义未验证，从紧归一）。
    let dir = tmp_dir("fence_norm");
    let path = dir.join("config.knowledge.json");
    std::fs::write(
        &path,
        r#"{"enabled":true,"pairs":[{"code_root":"D:/kb/code","info_root":"D:/kb/info","tiangong_load":"pointer"}]}"#,
    )
    .unwrap();
    let h = KnowledgeHandle::new(path);
    let roots = h.fence_roots();
    assert_eq!(
        roots,
        vec![PathBuf::from("D:\\kb\\code"), PathBuf::from("D:\\kb\\info")],
    );
    for r in &roots {
        assert!(
            !r.to_string_lossy().contains('/'),
            "围栏根残留正斜杠: {r:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_fence_roots_missing_config_fail_closed() {
    let h = KnowledgeHandle::new(PathBuf::from("Z:/nonexistent/config.knowledge.json"));
    assert!(h.fence_roots().is_empty(), "缺席配置 = 关闭态 = 空集");
}

// ---------- global_write_through_roots（第八轮横扫 2026-11-27） ----------

/// 全景清单辅助：构造 workspace 级 + agent 级配置布局（json 空串 = 该级
/// 不落配置文件——agent 目录在场但无知识库配置的生命周期常态）。
fn seed_global_ws(dir: &Path, workspace_cfg: Option<&str>, agents: &[(&str, &str)]) {
    if let Some(json) = workspace_cfg {
        let cfg_dir = dir.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("config.knowledge.json"), json).unwrap();
    }
    for (id, json) in agents {
        // 实体段布局（2026-11-30 收口）：agents/agent/<id>/home/config。
        let agent_cfg = dir
            .join("agents")
            .join("agent")
            .join(id)
            .join("home")
            .join("config");
        std::fs::create_dir_all(&agent_cfg).unwrap();
        if !json.is_empty() {
            std::fs::write(agent_cfg.join("config.knowledge.json"), json).unwrap();
        }
    }
}

fn expected_roots(paths: &[&str]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = paths
        .iter()
        .map(|s| {
            PathBuf::from(if cfg!(windows) {
                s.replace('/', "\\")
            } else {
                (*s).to_string()
            })
        })
        .collect();
    v.sort();
    v
}

#[test]
fn test_global_write_through_roots_merges_workspace_and_agents() {
    let dir = tmp_dir("global_merge");
    seed_global_ws(
        &dir,
        Some(
            r#"{"enabled":true,"pairs":[{"code_root":"D:/ws/proj","info_root":"D:/ws/info","tiangong_load":"pointer"}]}"#,
        ),
        &[
            (
                "ag-1",
                r#"{"enabled":true,"pairs":[{"code_root":"D:/ag1/proj","info_root":"D:/ag1/info","tiangong_load":"pointer"}]}"#,
            ),
            // ag-2 目录在但无知识库配置（agent 生命周期常态）→ 零贡献。
            ("ag-2", ""),
        ],
    );

    let roots = global_write_through_roots(&dir);
    assert_eq!(
        roots,
        expected_roots(&["D:/ws/info", "D:/ws/proj", "D:/ag1/info", "D:/ag1/proj"]),
        "workspace 级 + agent 级双根并集排序"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_global_write_through_roots_absent_everything_is_empty() {
    let dir = tmp_dir("global_absent");
    // 无 workspace 级配置、无 agents 目录 → 空集（全局盒 ini 回落 start 形态）。
    assert!(global_write_through_roots(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_global_write_through_roots_agent_disabled_no_contribution() {
    let dir = tmp_dir("global_disabled");
    seed_global_ws(
        &dir,
        Some(
            r#"{"enabled":true,"pairs":[{"code_root":"D:/ws/proj","info_root":"D:/ws/info","tiangong_load":"pointer"}]}"#,
        ),
        &[(
            "ag-off",
            r#"{"enabled":false,"pairs":[{"code_root":"D:/off/proj","info_root":"D:/off/info","tiangong_load":"pointer"}]}"#,
        )],
    );
    let roots = global_write_through_roots(&dir);
    assert_eq!(
        roots,
        expected_roots(&["D:/ws/info", "D:/ws/proj"]),
        "agent 级 disabled = 零贡献（其工具不重定向，无镜像写可穿透）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_global_write_through_roots_dedup_across_levels() {
    let dir = tmp_dir("global_dedup");
    let shared = r#"{"enabled":true,"pairs":[{"code_root":"D:/shared/proj","info_root":"D:/shared/info","tiangong_load":"pointer"}]}"#;
    seed_global_ws(&dir, Some(shared), &[("ag-same", shared)]);
    let roots = global_write_through_roots(&dir);
    assert_eq!(
        roots,
        expected_roots(&["D:/shared/info", "D:/shared/proj"]),
        "两级共享同一 pair → 排序去重单次"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 项目镜像记录（2026-12-01 项目臂）：镜像 home 与 selfbuilt 实体同住
/// `agents/agent/<uuid>/home`（agent_id=镜像 UUID）——全局盒写穿透扫描
/// 一层实体目录时天然覆盖，无需特判。本测试钉死该布局契约：镜像 home
/// 落 enabled 配对 → 双根进全局集（镜像写必须落真盘，困盒即静默丢失）。
#[test]
fn test_global_write_through_roots_project_mirror_contributes() {
    let dir = tmp_dir("global_project_mirror");
    // 镜像记录 UUID 形态 id（sync_project_agents 用 uuid simple）；扫描
    // 按 id 无语义，形态不影响结果——用 uuid 形态字符串贴近真实布局。
    seed_global_ws(
        &dir,
        None,
        &[(
            "3f9c2a1e8b7d4c6f9e0a1b2c3d4e5f60",
            r#"{"enabled":true,"pairs":[{"code_root":"D:/pm/proj","info_root":"D:/pm/info","tiangong_load":"pointer"}]}"#,
        )],
    );
    let roots = global_write_through_roots(&dir);
    assert_eq!(
        roots,
        expected_roots(&["D:/pm/info", "D:/pm/proj"]),
        "项目镜像 home 的 enabled 配对 → 双根进全局写穿透集（无特判天然覆盖）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- mirror_dir_missing_entries（list_dir 知识库合并视图） ----------
// 2026-12-04 用户拍板 A：物理列表并入镜像条目（本地缺席补进、跨 pair
// 去重、不打来源标记）。纯函数但含 read_dir IO——命中类断言一律真目录。

fn cfg_enabled(pairs: Vec<KnowledgePair>) -> KnowledgeConfig {
    KnowledgeConfig {
        enabled: true,
        pairs,
        tiangong: None,
    }
}

#[test]
fn test_mirror_listing_disabled_is_empty() {
    let cfg = KnowledgeConfig {
        enabled: false,
        pairs: vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)],
        tiangong: None,
    };
    let names = std::collections::HashSet::new();
    assert!(mirror_dir_missing_entries(Path::new("C:/code"), &names, &cfg).is_empty());
}

#[test]
fn test_mirror_listing_outside_subtree_is_empty() {
    let cfg = cfg_enabled(vec![pair("C:/code", "C:/info", TIANGONG_LOAD_POINTER)]);
    let names = std::collections::HashSet::new();
    // 子树外（兄弟目录 / 前缀字符串相同但组件不同）。
    assert!(mirror_dir_missing_entries(Path::new("C:/other"), &names, &cfg).is_empty());
    assert!(mirror_dir_missing_entries(Path::new("C:/code-x"), &names, &cfg).is_empty());
}

#[test]
fn test_mirror_listing_root_and_subdir_entries() {
    let dir = tmp_dir("mirror_listing_tree");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(code.join("src")).unwrap();
    std::fs::create_dir_all(&info).unwrap();
    std::fs::create_dir_all(info.join("src")).unwrap();
    std::fs::write(info.join("TIANGONG.md"), "# map").unwrap();
    std::fs::write(info.join("src").join("main.rs.md"), "summary").unwrap();
    std::fs::create_dir(info.join("docs")).unwrap();
    let cfg = cfg_enabled(vec![pair(
        &code.to_string_lossy(),
        &info.to_string_lossy(),
        TIANGONG_LOAD_POINTER,
    )]);
    let names = std::collections::HashSet::new();

    // 根层：镜像三样（TIANGONG.md 文件 / docs 子目录 / src 子目录）。
    let root = mirror_dir_missing_entries(&code, &names, &cfg);
    // 目录 size = 文件系统元数据 len（与物理行 `[dir] (N bytes)` 同形，
    // 枚举面不双标）：NTFS 恒 0、ext4 恒 4096——平台事实。期望值运行时
    // 取自真目录而非硬编码 0（BUG-20261204-048：硬编码是 Windows 开发机
    // 假设，Linux CI 必红——coverage 腿实录 left 4096 / right 0）。
    let dir_len = |p: &Path| std::fs::metadata(p).unwrap().len();
    assert_eq!(
        root,
        vec![
            ("TIANGONG.md".to_string(), "file", 5),
            ("docs".to_string(), "dir", dir_len(&info.join("docs"))),
            ("src".to_string(), "dir", dir_len(&info.join("src"))),
        ]
    );
    // 子目录 rel：镜像 src 内条目。
    let src = mirror_dir_missing_entries(&code.join("src"), &names, &cfg);
    assert_eq!(src, vec![("main.rs.md".to_string(), "file", 7)]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mirror_listing_physical_names_filtered_and_pair_dedup() {
    let dir = tmp_dir("mirror_listing_dedup");
    let code_a = dir.join("code_a");
    let code_b = dir.join("code_b");
    let info = dir.join("info");
    for d in [&code_a, &code_b, &info] {
        std::fs::create_dir_all(d).unwrap();
    }
    // 双 pair 挂同一 info 根：同名条目跨 pair 只出现一次。
    let cfg = cfg_enabled(vec![
        pair(
            &code_a.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        ),
        pair(
            &code_b.to_string_lossy(),
            &info.to_string_lossy(),
            TIANGONG_LOAD_POINTER,
        ),
    ]);
    std::fs::write(info.join("a.md"), "x").unwrap();
    std::fs::write(info.join("b.md"), "yy").unwrap();
    // 物理已有名剔除（b.md 本地已在）。
    let names: std::collections::HashSet<String> = ["b.md".to_string()].into_iter().collect();
    let out = mirror_dir_missing_entries(&code_a, &names, &cfg);
    assert_eq!(out, vec![("a.md".to_string(), "file", 1)]);
    // 空物理集 → 双条目都补进（去重：b.md 第二 pair 不重复）。
    let names_empty = std::collections::HashSet::new();
    let out = mirror_dir_missing_entries(&code_b, &names_empty, &cfg);
    assert_eq!(
        out,
        vec![
            ("a.md".to_string(), "file", 1),
            ("b.md".to_string(), "file", 2),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mirror_listing_missing_mirror_dir_is_empty() {
    // config 字面路径（镜像目录在盘上不存在）→ read_dir Err 安静跳过。
    let cfg = cfg_enabled(vec![pair(
        "C:/code",
        "C:/no-such-info-root",
        TIANGONG_LOAD_POINTER,
    )]);
    let names = std::collections::HashSet::new();
    assert!(mirror_dir_missing_entries(Path::new("C:/code"), &names, &cfg).is_empty());
}

#[test]
fn test_mirror_listing_lexical_normalization() {
    // `..`/`.` 组件归一后仍命中（BUG-20261127-047 同款纪律：先归一再
    // 判定）。
    let dir = tmp_dir("mirror_listing_lexical");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("x.md"), "z").unwrap();
    let cfg = cfg_enabled(vec![pair(
        &code.to_string_lossy(),
        &info.to_string_lossy(),
        TIANGONG_LOAD_POINTER,
    )]);
    let names = std::collections::HashSet::new();
    let drifted = code.join("sub").join("..").join(".");
    let out = mirror_dir_missing_entries(&drifted, &names, &cfg);
    assert_eq!(out, vec![("x.md".to_string(), "file", 1)]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(windows)]
fn test_mirror_listing_code_root_verbatim_spelling_hit() {
    // BUG-20261204-038 同族回归锁：code_root 配置 verbatim 形态（`\\?\`
    // 前缀）+ dir 围栏 resolved 真实拼写——修复前组件级前缀匹配 miss
    // （Prefix 组件结构不同），合并视图静默失效；归一后双侧同源命中。
    let dir = tmp_dir("mirror_listing_verbatim");
    let code = dir.join("code");
    let info = dir.join("info");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("v.md"), "w").unwrap();
    let cfg = cfg_enabled(vec![pair(
        &format!(r"\\?\{}", code.display()),
        &info.to_string_lossy(),
        TIANGONG_LOAD_POINTER,
    )]);
    let names = std::collections::HashSet::new();
    // dir = TempDir 真实拼写（resolve_tool_path resolved 输出同构）。
    let out = mirror_dir_missing_entries(&code, &names, &cfg);
    assert_eq!(out, vec![("v.md".to_string(), "file", 1)]);
    // 子目录 rel 同理（resolved dir 子层 + verbatim 配置根）。
    let src = code.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(info.join("src")).unwrap();
    std::fs::write(info.join("src").join("lib.rs.md"), "s").unwrap();
    let out = mirror_dir_missing_entries(&src, &names, &cfg);
    assert_eq!(out, vec![("lib.rs.md".to_string(), "file", 1)]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Windows 优先真 symlink_dir（需管理员），失败回落 junction（mklink /J
/// 免提权，loop_tools knowledge_redirect_tests 同款降级链）；Unix 直接
/// symlink。
fn make_dir_link_local(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::symlink_dir;
        if symlink_dir(target, link).is_ok() {
            return;
        }
        let out = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("spawn cmd mklink");
        assert!(
            out.status.success(),
            "创建目录链接失败: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn test_mirror_listing_marks_links_without_size() {
    // 防线（2026-12-04 边界批）：镜像里的链接条目 kind="link" 且不透
    // size——不撒谎成 dir/file（枚举面不得双标，BUG-20261204-028 同族）；
    // 物理清单 [link] 行同形，模型读到的是同一个词表。
    let dir = tmp_dir("mirror_listing_link");
    let code = dir.join("code");
    let info = dir.join("info");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::create_dir_all(&info).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(info.join("TIANGONG.md"), "# map").unwrap();
    make_dir_link_local(&outside, &info.join("linked"));
    let cfg = cfg_enabled(vec![pair(
        &code.to_string_lossy(),
        &info.to_string_lossy(),
        TIANGONG_LOAD_POINTER,
    )]);
    let names = std::collections::HashSet::new();
    let out = mirror_dir_missing_entries(&code, &names, &cfg);
    assert_eq!(
        out,
        vec![
            ("TIANGONG.md".to_string(), "file", 5),
            ("linked".to_string(), "link", 0),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- SHELL_VIEW_NOTE（list 合并视图配套提示句，2026-12-04 C） ----------
// pointer 与 full 两渲染形态尾部都带提示句；堵「shell/exec 视图确认 →
// 脚本直写」旁路。

#[test]
fn test_pointer_decl_carries_shell_view_note() {
    let s = render_pointer_decl(&[String::new()]);
    assert!(s.contains("若有需求可读"), "{s}");
    assert!(s.contains("list_dir"), "提示句应点名 list_dir: {s}");
    assert!(s.ends_with("请用 list_dir 或 read_file 工具核对。"), "{s}");
}

#[test]
fn test_full_section_carries_shell_view_note() {
    let p = Path::new("C:/info/TIANGONG.md");
    let s = render_full_section(p, "# map\nbody");
    assert!(
        s.contains("# 天工（TIANGONG.md 全文注入，full 模式）"),
        "{s}"
    );
    assert!(s.contains("list_dir"), "提示句应点名 list_dir: {s}");
    assert!(s.ends_with("请用 list_dir 或 read_file 工具核对。"), "{s}");
}

// ---------------------------------------------------------------------------
// BUG-20261226-043：子目录枚举分类（NotFound / 读失败分流，清单缺项可见）
// ---------------------------------------------------------------------------

/// NotFound = Ok(None)（缺席合法形态）；合法目录 = Ok(Some(字典序子目录，
/// 只含目录)；目录路径是文件 = Err 点名路径——静默吞会让层级清单/写穿透
/// 清单无声缺项。
#[test]
fn read_subdirs_classified_split_not_found_failure_and_entries() {
    let dir = tmp_dir("r6706_subdirs");
    std::fs::create_dir_all(dir.join("b_sub")).unwrap();
    std::fs::create_dir_all(dir.join("a_sub")).unwrap();
    std::fs::write(dir.join("plain_file.txt"), "x").unwrap();

    let out = read_subdirs_classified(&dir).expect("合法目录应枚举成功");
    let subdirs = out.expect("有子目录");
    let names: Vec<String> = subdirs
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["a_sub".to_string(), "b_sub".to_string()],
        "字典序 + 只含目录"
    );

    // 对照臂：目录缺席 = 合法 None。
    assert!(
        read_subdirs_classified(&dir.join("nope"))
            .expect("缺席不失败")
            .is_none()
    );

    // 根级读失败（路径是文件）= Err 点名路径。
    let file_path = dir.join("as_file");
    std::fs::write(&file_path, "not a dir").unwrap();
    let err = read_subdirs_classified(&file_path).expect_err("根级读失败必须 Err");
    assert!(err.contains("读目录"), "{err}");
    assert!(
        err.contains(file_path.display().to_string().as_str()),
        "错误须点名目录: {err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 声明装配降级不炸：code_root 不可读（路径是文件）时 knowledge_decl_section
/// 仍返回（降级 = WARN + 清单缺项可见），不得 panic / 整体缺席连锁。
#[test]
fn knowledge_decl_section_degrades_when_code_root_unreadable() {
    let dir = tmp_dir("r6706_decl_degrade");
    let code = dir.join("code_root");
    std::fs::write(&code, "not a dir").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.display().to_string(),
            &dir.join("info").display().to_string(),
            TIANGONG_LOAD_POINTER,
        )],
        tiangong: None,
    };
    // 不可读根 = 根层 TIANGONG 不存在 → 声明 None（无命中），但路径必须
    // 走完枚举分类臂不 panic。
    let _ = knowledge_decl_section(&cfg);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_decl_full_mode_transient_read_failure_falls_back_stale() {
    // BUG-20261229-005：full 模式瞬时读失败（目录占位 = 非 NotFound Err，
    // metadata Ok len=0 不过体积护栏）回落上一已知好态全文，稳定块字节
    // 不翻动；真实移除（NotFound）仍降级 pointer 如实反映。
    let code = tmp_dir("decl_full_transient");
    std::fs::write(code.join("TIANGONG.md"), "# 地图\n层级一。").unwrap();
    let cfg = KnowledgeConfig {
        enabled: true,
        pairs: vec![pair(
            &code.to_string_lossy(),
            "C:/unused_info",
            TIANGONG_LOAD_FULL,
        )],
        tiangong: None,
    };
    // 首读成功，sticky 缓存建立。
    let section = knowledge_decl_section(&cfg).unwrap();
    assert!(section.contains("# 地图"), "{section}");
    // 故障注入：TIANGONG.md 换成目录（read_to_string 恒非 NotFound Err）。
    std::fs::remove_file(code.join("TIANGONG.md")).unwrap();
    std::fs::create_dir(code.join("TIANGONG.md")).unwrap();
    let section2 = knowledge_decl_section(&cfg).unwrap();
    assert!(
        section2.contains("全文注入，full 模式"),
        "瞬时读失败必须回落上一已知全文: {section2}"
    );
    assert!(section2.contains("# 地图"), "{section2}");
    // 收尾：目录删除（NotFound）→ 降级 pointer 如实反映。
    std::fs::remove_dir(code.join("TIANGONG.md")).unwrap();
    // 真实移除 = 无命中 = 声明段 None（既有语义，同文件首个测试钉过）。
    let section3 = knowledge_decl_section(&cfg);
    assert!(
        section3.is_none(),
        "真实移除后声明段必须 None: {section3:?}"
    );
    let _ = std::fs::remove_dir_all(&code);
}
