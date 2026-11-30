// 复合 feature 镜像对账回归锁（BUG-20261130-091）。
//
// 契约：cargo `[features]` 表里的复合条目（条目 A 的列表引用条目 B）会
// **静默传递拉取** B——用户显式关掉 B 也拦不住 cargo 的蕴含语义。清单的
// `depends` 字段是唯一能把这层蕴含翻成可见约束的通道（TUI 联动勾选 +
// export::validate 拒绝矛盾选择），因此 **cargo 复合拉取集合与清单
// depends 集合必须恒等**（双向）：
// 1. cargo 拉了 X 而清单没声明 → 用户关 X 的勾选静默失真（本 BUG 的六处缺口）；
// 2. 清单声明了 X 而 cargo 没拉 → TUI 强迫勾选不存在的依赖、preset 与
//    cargo 实况分叉（反方向漂移）。
// 既有策略声明在 sandbox-mxc 清单条目注释（「cargo 复合 feature 蕴含
// sandbox，export.validate 的 depends 与之同向」）——首提只覆盖了
// sandbox-mxc/vm-display 两个新条目，八个复合条目漏了六个，且 export
// 管线全程不调 validate（矛盾 .config 直通 cargo 命令行）。
//
// 两个层面：
// 1. fixture 级：check_problems 必须双向报 MIRROR-DRIFT；composite_pulls
//    的过滤语义（dep: 链接与跨 crate 路径不算拉取）。
// 2. 真实仓级：scripts/customize/features.toml 与 nemesisbot/Cargo.toml
//    的复合拉取/depends 恒等（防再度分叉）。

use super::*;

fn fixture_scan(cargo_toml: &str) -> cargo_scan::ScanResult {
    cargo_scan::scan_text(cargo_toml).unwrap()
}

fn fixture_manifest(features_toml: &str) -> FeatureManifest {
    FeatureManifest::parse(features_toml).unwrap()
}

// alpha 复合拉取 sandbox（own feature）；dep: 链接与跨 crate 路径不算。
const CARGO_MATCHING: &str = r#"
[features]
default = ["alpha"]
alpha = ["sandbox", "dep:nemesis-x", "nemesis-web/events"]
sandbox = []
beta = []
"#;

const MANIFEST_MATCHING: &str = r#"
[[feature]]
id = "alpha"
default = true
depends = ["sandbox"]

[[feature]]
id = "sandbox"
default = false

[[feature]]
id = "beta"
default = false
"#;

#[test]
fn composite_pulls_filters_dep_links_and_cross_crate_paths() {
    let scan = fixture_scan(CARGO_MATCHING);
    let pulls = scan.composite_pulls("alpha");
    assert_eq!(
        pulls,
        vec!["sandbox".to_string()],
        "只认同表 own feature；dep: 链接与含 / 的跨 crate 路径不算复合拉取"
    );
    assert!(scan.composite_pulls("sandbox").is_empty());
    assert!(scan.composite_pulls("不存在").is_empty());
}

#[test]
fn check_flags_cargo_pull_missing_from_manifest_depends() {
    // 缺口方向（本 BUG 实况）：cargo 拉了 sandbox，清单 alpha 无 depends。
    let scan = fixture_scan(CARGO_MATCHING);
    let manifest = fixture_manifest(
        r#"
[[feature]]
id = "alpha"
default = true

[[feature]]
id = "sandbox"
default = false

[[feature]]
id = "beta"
default = false
"#,
    );
    let problems = check_problems(&scan, &manifest);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("alpha") && p.contains("sandbox") && p.contains("MIRROR-DRIFT")),
        "cargo 复合拉取而清单未声明 depends 必须被报出（BUG-20261130-091）: {problems:?}"
    );
}

#[test]
fn check_flags_manifest_depends_missing_from_cargo_pulls() {
    // 反方向：清单声明 security 但 cargo alpha 不拉——TUI 会强迫勾选
    // cargo 实况里不存在的蕴含。
    let scan = fixture_scan(CARGO_MATCHING);
    let manifest = fixture_manifest(
        r#"
[[feature]]
id = "alpha"
default = true
depends = ["sandbox", "security"]

[[feature]]
id = "sandbox"
default = false

[[feature]]
id = "beta"
default = false

[[feature]]
id = "security"
default = false
"#,
    );
    let problems = check_problems(&scan, &manifest);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("alpha") && p.contains("security") && p.contains("MIRROR-DRIFT")),
        "清单 declares 而 cargo 不拉的方向也必须报出（双向）: {problems:?}"
    );
    // sandbox 方向对齐，不得误报。
    assert!(
        !problems
            .iter()
            .any(|p| p.contains("sandbox") && p.contains("MIRROR-DRIFT")),
        "已对齐的 sandbox 不得误报: {problems:?}"
    );
}

#[test]
fn check_silent_when_mirror_matches() {
    let scan = fixture_scan(CARGO_MATCHING);
    let manifest = fixture_manifest(MANIFEST_MATCHING);
    let problems = check_problems(&scan, &manifest);
    assert!(
        problems.is_empty(),
        "id/default/镜像三面均对齐时不得有漂移报告: {problems:?}"
    );
}

// ---------------------------------------------------------------------------
// 真实仓文件对账（防再度分叉的回归锁本体）
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

#[test]
fn real_repo_composite_pulls_mirror_declared_depends() {
    let root = repo_root();
    let scan = cargo_scan::scan_file(&root.join("nemesisbot").join("Cargo.toml"))
        .expect("read real nemesisbot/Cargo.toml");
    let manifest =
        FeatureManifest::load(&root.join("scripts").join("customize").join("features.toml"))
            .expect("read real features.toml");

    // 健全性守卫：真实仓必须存在复合条目，否则本测试空转（全部裁掉的
    // 未来形态应改写本测试而非静默通过）。
    let composites: Vec<String> = scan
        .names()
        .into_iter()
        .filter(|n| !scan.composite_pulls(n).is_empty())
        .collect();
    assert!(
        !composites.is_empty(),
        "真实仓无复合 feature 条目——镜像锁空转，请复核"
    );

    // 双向恒等：cargo 拉取集合 == 清单 depends 集合（逐条目比对）。
    for name in &composites {
        let cargo_pulls = scan.composite_pulls(name);
        let declared = manifest
            .features
            .iter()
            .find(|f| f.id == *name)
            .map(|f| f.depends.clone())
            .unwrap_or_else(|| panic!("清单缺条目 {name}（STALE 由 check 另行覆盖）"));
        let missing: Vec<&String> = cargo_pulls
            .iter()
            .filter(|p| !declared.iter().any(|d| d == *p))
            .collect();
        let stale: Vec<&String> = declared
            .iter()
            .filter(|d| !cargo_pulls.iter().any(|p| p == *d))
            .collect();
        assert!(
            missing.is_empty() && stale.is_empty(),
            "复合条目 {name} 镜像分叉（BUG-20261130-091）\
             \n  cargo 拉取但清单未声明: {:?}\
             \n  清单声明但 cargo 不拉取: {:?}",
            missing,
            stale,
        );
    }
}

/// 行为锁（修复面 ②）：矛盾 .config（eval=on + sandbox/security=off，本
/// BUG 的实际缺口形态）必须被 export::validate 拒绝——run_export 的
/// fail-closed 闸以它为闸门；没有这条，闸形同虚设。
#[test]
fn real_repo_validate_rejects_contradictory_config() {
    let root = repo_root();
    let manifest =
        FeatureManifest::load(&root.join("scripts").join("customize").join("features.toml"))
            .expect("read real features.toml");

    // eval 依赖 sandbox+security（BUG-20261130-091 补声明）；构造 eval=on
    // 但依赖全关的 .config，validate 必须报 depends 违例。
    let mut cfg = BuildConfig::from_defaults(&manifest);
    cfg.set_bool("eval", true);
    cfg.set_bool("sandbox", false);
    cfg.set_bool("security", false);
    let problems = export::validate(&cfg, &manifest);
    assert!(
        problems.iter().any(|p| p.contains("eval")),
        "eval=on + sandbox/security=off 的矛盾 .config 必须被 validate 拒绝: {problems:?}"
    );
}
