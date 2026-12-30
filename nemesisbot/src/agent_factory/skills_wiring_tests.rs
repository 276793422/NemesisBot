//! BUG-20261216-022 skills 面接线测试（headless run / ACP / mcp-serve 与
//! gateway 同源）。
//!
//! 覆盖面（[`maybe_skills_family`] helper 本体）：
//! - loader 恒建（gateway 同语义——loader 构造不依赖目录在场）；
//! - registry 按 `workspace/config/config.skills.json` 在场+可解析装配：
//!   缺席 = None（诚实缺席）/ 合法 = Some / 损坏 = None（warn 不 panic）。
//!
//! 纯临时目录 IO（读一个小 config 文件），无进程级全局态，无需
//! GLOBAL_STATE_LOCK。seed_disabled 只读传入 Vec，不触盘。

use super::shared::maybe_skills_family;

/// 独立临时 home（workspace 由 helper 内部按 home/workspace 拼接）。
fn fresh_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nb_skills_wiring_{}_{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock before epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("workspace")).expect("create temp workspace");
    dir
}

#[test]
fn loader_always_present_even_without_onboard() {
    // gateway 同语义：loader 构造无条件（目录缺席 = 空技能面常态）。
    let home = fresh_home("loader");
    let cfg = nemesis_config::Config::default();
    let (loader, _registry) = maybe_skills_family(&home, &cfg);
    assert!(loader.is_some(), "skills loader must always assemble");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn skills_enabled_false_disables_whole_family() {
    // BUG-20261230-011：显式 false = 技能族整体不装配（loader/registry 均
    // None，四个 skills 工具诚实缺席）。registry 文件在场也必须 None——
    // 证明闸在族漏斗本体短路，不是 registry 自身缺席。
    let home = fresh_home("disabled");
    let cfg_dir = home.join("workspace").join("config");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::write(cfg_dir.join("config.skills.json"), "{}").expect("write skills config");
    let cfg = nemesis_config::Config {
        skills: Some(nemesis_config::SkillsConfig {
            enabled: false,
            ..Default::default()
        }),
        ..Default::default()
    };
    let (loader, registry) = maybe_skills_family(&home, &cfg);
    assert!(loader.is_none(), "skills.enabled=false => loader absent");
    assert!(
        registry.is_none(),
        "skills.enabled=false => registry absent even with valid config.skills.json"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn skills_section_absent_keeps_family_enabled() {
    // BUG-20261230-011：段缺席（存量工作区升级形态，无 skills 段的旧
    // config.json）= true——缺省臂与 Default 臂同源收敛，历史行为不变。
    let home = fresh_home("absent_section");
    let cfg_dir = home.join("workspace").join("config");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::write(cfg_dir.join("config.skills.json"), "{}").expect("write skills config");
    let cfg = nemesis_config::Config::default();
    let (loader, registry) = maybe_skills_family(&home, &cfg);
    assert!(loader.is_some(), "absent skills section => loader present");
    assert!(
        registry.is_some(),
        "absent skills section => registry still assembles from config.skills.json"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn registry_master_switch_false_honest_absent_loader_kept() {
    // BUG-20261230-012：config.skills.json 顶层 enabled=false = registry
    // 不装配（find_skills/install_skill 缺席）；loader 不受此键——管 loader
    // 的是主 config.json 的 skills.enabled（BUG-20261230-011）。
    let home = fresh_home("registry_off");
    let cfg_dir = home.join("workspace").join("config");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::write(cfg_dir.join("config.skills.json"), r#"{"enabled": false}"#)
        .expect("write skills config");
    let cfg = nemesis_config::Config::default();
    let (loader, registry) = maybe_skills_family(&home, &cfg);
    assert!(
        loader.is_some(),
        "registry master switch must not gate the loader"
    );
    assert!(
        registry.is_none(),
        "registry enabled=false => registry honestly absent"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn registry_honest_absent_without_config_file() {
    let home = fresh_home("no_cfg");
    let cfg = nemesis_config::Config::default();
    let (_loader, registry) = maybe_skills_family(&home, &cfg);
    assert!(
        registry.is_none(),
        "no config.skills.json => search/install honestly absent"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn registry_loads_from_config_file() {
    let home = fresh_home("with_cfg");
    let cfg_dir = home.join("workspace").join("config");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    // RegistryConfig 全字段 serde default——`{}` 即合法最小形态。
    std::fs::write(cfg_dir.join("config.skills.json"), "{}").expect("write skills config");
    let cfg = nemesis_config::Config::default();
    let (_loader, registry) = maybe_skills_family(&home, &cfg);
    assert!(
        registry.is_some(),
        "valid config.skills.json => registry assembles (find_skills/install_skill present)"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn registry_corrupt_config_honest_absent_not_panic() {
    let home = fresh_home("corrupt");
    let cfg_dir = home.join("workspace").join("config");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::write(cfg_dir.join("config.skills.json"), "{ not json").expect("write corrupt");
    let cfg = nemesis_config::Config::default();
    let (_loader, registry) = maybe_skills_family(&home, &cfg);
    assert!(
        registry.is_none(),
        "corrupt config => registry None (gateway 同 warn-None 语义)"
    );
    let _ = std::fs::remove_dir_all(&home);
}
