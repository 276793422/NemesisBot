//! nemesis-build-config — CLI entry point.
//!
//! Run with no subcommand to launch the TUI:
//!     nemesis-build-config
//!
//! Subcommands:
//!     init                 scaffold/refresh features.toml from nemesisbot/Cargo.toml
//!     check                verify manifest <-> Cargo.toml in sync
//!     list                 print features + current selection
//!     export --features    print comma-separated enabled features
//!     export --profile     print build profile
//!     export --cmd         print full cargo command
//!     has-config           exit 0 if a .config exists, else 1
//!     load <preset>        copy scripts/customize/profiles/<preset>.config to .config

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use nemesis_build_config::{
    cargo_scan,
    config::BuildConfig,
    export,
    manifest::{DefaultVal, FeatureManifest, FeatureSpec},
};

#[derive(Parser)]
#[command(
    name = "nemesis-build-config",
    about = "menuconfig-style build configurator for NemesisBot feature trimming"
)]
struct Cli {
    /// Project root (default: current directory).
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Scaffold (or refresh) scripts/customize/features.toml from nemesisbot/Cargo.toml.
    Init,
    /// Verify the manifest is in sync with nemesisbot/Cargo.toml.
    Check,
    /// Print features + current selection.
    List,
    /// Translate the saved .config into cargo build arguments.
    Export {
        #[arg(long)]
        features: bool,
        #[arg(long)]
        profile: bool,
        #[arg(long)]
        cmd: bool,
        /// Render `web/.env` (VITE_FEATURE_<ID>=<bool>) for frontend gating.
        #[arg(long)]
        frontend_env: bool,
    },
    /// Exit 0 if a .config exists, else 1.
    HasConfig,
    /// Load a preset from scripts/customize/profiles/<name>.config.
    Load { name: String },
}

// ----- path helpers (all relative to project root) -----
fn manifest_path(root: &Path) -> PathBuf {
    root.join("scripts/customize/features.toml")
}
fn config_path(root: &Path) -> PathBuf {
    root.join("scripts/customize/.config")
}
fn profiles_dir(root: &Path) -> PathBuf {
    root.join("scripts/customize/profiles")
}
fn nemesisbot_cargo(root: &Path) -> PathBuf {
    root.join("nemesisbot/Cargo.toml")
}

fn category_for(id: &str) -> &'static str {
    if id.starts_with("channels-") {
        "channels"
    } else if id == "build-profile" {
        "build"
    } else {
        "subsystems"
    }
}

/// Build a manifest scaffold from a Cargo.toml scan, merging any human-curated
/// metadata (label/desc/category/options) from an existing manifest.
fn scaffold(scan: &cargo_scan::ScanResult, existing: Option<&FeatureManifest>) -> FeatureManifest {
    let mut features: Vec<FeatureSpec> = Vec::new();
    for name in scan.names() {
        let prev = existing
            .and_then(|m| m.features.iter().find(|f| f.id == name))
            .cloned();
        let spec = if let Some(p) = prev {
            // keep curated fields; refresh default from reality
            FeatureSpec {
                default: DefaultVal::Bool(scan.is_default(&name)),
                ..p
            }
        } else {
            FeatureSpec {
                id: name.clone(),
                label: name.clone(),
                desc: String::new(),
                category: category_for(&name).to_string(),
                feature_type: None,
                default: DefaultVal::Bool(scan.is_default(&name)),
                options: Vec::new(),
                depends: Vec::new(),
                conflicts: Vec::new(),
            }
        };
        features.push(spec);
    }
    // always (re)ensure the build-profile enum entry
    if !features.iter().any(|f| f.id == "build-profile") {
        let prev = existing
            .and_then(|m| m.features.iter().find(|f| f.id == "build-profile"))
            .cloned();
        features.push(prev.unwrap_or(FeatureSpec {
            id: "build-profile".to_string(),
            label: "构建 profile".to_string(),
            desc: "release（默认，带 unwind）/ iotsmall（最小体积，panic=abort）".to_string(),
            category: "build".to_string(),
            feature_type: Some("enum".to_string()),
            default: DefaultVal::Str("release".to_string()),
            options: vec!["release".to_string(), "iotsmall".to_string()],
            depends: Vec::new(),
            conflicts: Vec::new(),
        }));
    }
    FeatureManifest { features }
}

fn run_init(root: &Path) -> Result<()> {
    let scan = cargo_scan::scan_file(&nemesisbot_cargo(root))
        .with_context(|| "scanning nemesisbot/Cargo.toml")?;
    let mpath = manifest_path(root);
    let existing = if mpath.exists() {
        FeatureManifest::load(&mpath).ok()
    } else {
        None
    };
    let fresh = scaffold(&scan, existing.as_ref());
    if let Some(parent) = mpath.parent() {
        std::fs::create_dir_all(parent)?;
    }
    fresh.save(&mpath)?;
    println!(
        "✓ wrote {} ({} features)",
        mpath.display(),
        fresh.features.len()
    );
    println!(
        "  hand-edit descriptions/categories there, then run `nemesis-build-config` to configure."
    );
    Ok(())
}

/// Compare the Cargo.toml scan against the manifest; returns human-readable
/// problem lines. S12b batch: extracted verbatim from `run_check` so the
/// STALE/MISSING classification is testable without hitting the
/// `std::process::exit(1)` that `run_check` performs on nonzero results.
fn check_problems(scan: &cargo_scan::ScanResult, manifest: &FeatureManifest) -> Vec<String> {
    let cargo_names: std::collections::BTreeSet<String> = scan.names().into_iter().collect();
    let manifest_bool_ids: std::collections::BTreeSet<String> = manifest
        .features
        .iter()
        .filter(|f| !f.is_enum() && f.id != "build-profile")
        .map(|f| f.id.clone())
        .collect();

    let mut problems = Vec::new();
    for id in manifest_bool_ids.iter() {
        if !cargo_names.contains(id) {
            problems.push(format!(
                "STALE: manifest has `{id}` but nemesisbot/Cargo.toml does not"
            ));
        }
    }
    for id in cargo_names.iter() {
        if !manifest_bool_ids.contains(id) {
            problems.push(format!(
                "MISSING: nemesisbot/Cargo.toml has `{id}` but manifest does not (run `init`)"
            ));
        }
    }

    // Default-set reconciliation (BUG-20261102-307): the manifest's
    // `default = true` bool features must exactly match the Cargo
    // `default = [...]` array — the manifest default seeds the TUI's
    // from-scratch `.config`, the Cargo array is what an uncustomized
    // `cargo build` turns on; a divergence means the two "default full
    // build" entries produce different feature surfaces. vm-display
    // shipped with such a divergence that the id-only check above never
    // saw. Enum defaults (build-profile) are strings — excluded.
    let cargo_defaults: std::collections::BTreeSet<String> =
        scan.default_enabled().into_iter().collect();
    let manifest_defaults: std::collections::BTreeSet<String> = manifest
        .features
        .iter()
        .filter(|f| !f.is_enum() && f.default.as_bool() == Some(true))
        .map(|f| f.id.clone())
        .collect();
    for id in manifest_defaults.difference(&cargo_defaults) {
        problems.push(format!(
            "DEFAULT-DRIFT: manifest `default = true` for `{id}` but nemesisbot/Cargo.toml `default` does not enable it"
        ));
    }
    for id in cargo_defaults.difference(&manifest_defaults) {
        problems.push(format!(
            "DEFAULT-DRIFT: nemesisbot/Cargo.toml `default` enables `{id}` but manifest `default` is not true (run `init`)"
        ));
    }

    // Composite-feature mirror (BUG-20261130-091): whenever a cargo feature
    // pulls other own features (composite entry), the manifest must declare
    // the same set via `depends`. Rationale: cargo pull semantics silently
    // override a user's explicit "off" — a .config with `eval` on but
    // `sandbox`/`security` off builds a binary that contradicts the TUI
    // selection, and the frontend env diverges the same way. Policy stated on
    // the sandbox-mxc manifest entry ("cargo 复合 feature 蕴含 sandbox，
    // export.validate 的 depends 与之同向") — this check makes it enforced
    // for ALL composite entries, bidirectionally (missing declaration and
    // stale declaration both reported).
    for f in manifest
        .features
        .iter()
        .filter(|f| !f.is_enum() && f.id != "build-profile")
    {
        let cargo_pulls = scan.composite_pulls(&f.id);
        if cargo_pulls.is_empty() && f.depends.is_empty() {
            continue;
        }
        for p in &cargo_pulls {
            if !f.depends.iter().any(|d| d == p) {
                problems.push(format!(
                    "MIRROR-DRIFT: cargo feature `{}` pulls `{p}` but manifest `depends` does not declare it",
                    f.id
                ));
            }
        }
        for d in &f.depends {
            if !cargo_pulls.iter().any(|p| p == d) {
                problems.push(format!(
                    "MIRROR-DRIFT: manifest feature `{}` `depends` declares `{d}` but the cargo entry does not pull it",
                    f.id
                ));
            }
        }
    }
    problems
}

fn run_check(root: &Path) -> Result<()> {
    let scan = cargo_scan::scan_file(&nemesisbot_cargo(root))?;
    let manifest = FeatureManifest::load(&manifest_path(root))?;

    let problems = check_problems(&scan, &manifest);
    if problems.is_empty() {
        println!(
            "✓ manifest in sync with nemesisbot/Cargo.toml ({} features)",
            scan.names().len()
        );
        Ok(())
    } else {
        for p in &problems {
            println!("{p}");
        }
        std::process::exit(1);
    }
}

fn load_config_or_default(root: &Path, manifest: &FeatureManifest) -> Result<BuildConfig> {
    let cpath = config_path(root);
    if cpath.exists() {
        BuildConfig::load(&cpath)
    } else {
        Ok(BuildConfig::from_defaults(manifest))
    }
}

fn run_list(root: &Path) -> Result<()> {
    let manifest = FeatureManifest::load(&manifest_path(root))?;
    let cfg = load_config_or_default(root, &manifest)?;
    let problems = export::validate(&cfg, &manifest);
    for f in &manifest.features {
        let val = if f.is_enum() {
            cfg.get_enum(&f.id).unwrap_or("?").to_string()
        } else {
            match cfg.get_bool(&f.id) {
                Some(true) => "on".to_string(),
                _ => "off".to_string(),
            }
        };
        println!("{:<20} {:<6} {}", f.id, val, f.label);
    }
    if !problems.is_empty() {
        println!("\n⚠ config validation problems:");
        for p in &problems {
            println!("  - {p}");
        }
    }
    Ok(())
}

fn run_export(
    root: &Path,
    feats: bool,
    profile: bool,
    cmd: bool,
    frontend_env: bool,
) -> Result<()> {
    let cpath = config_path(root);
    if !cpath.exists() {
        // No customization => signal to the bridge script to do a default build.
        anyhow::bail!(
            "no .config at {} (run `nemesis-build-config` to create one)",
            cpath.display()
        );
    }
    let cfg = BuildConfig::load(&cpath)?;
    // Fail-closed validation gate (BUG-20261130-091): validate ran only in
    // `check`/`list` before — an export from a contradictory .config (depends/
    // conflicts/unknown id) silently produced a cargo invocation that did not
    // match the selection (cargo composite pulls override explicit "off") and
    // a diverging frontend env. Every export mode now refuses to emit anything
    // for an invalid config; the customize scripts treat the nonzero exit as
    // fatal before any build artifact is produced.
    {
        let manifest = FeatureManifest::load(&manifest_path(root))?;
        let problems = export::validate(&cfg, &manifest);
        if !problems.is_empty() {
            for p in &problems {
                eprintln!("{p}");
            }
            // bail (not process::exit): main's `Result` turns this into exit
            // code 1 with the message on stderr — observably identical for the
            // bridge scripts, and the gate stays testable in-process.
            anyhow::bail!(
                "export aborted: .config validation failed — fix via the TUI or inspect with `nemesis-build-config check`"
            );
        }
    }
    if frontend_env {
        let manifest = FeatureManifest::load(&manifest_path(root))?;
        print!("{}", export::frontend_env(&cfg, &manifest));
        return Ok(());
    }
    if feats {
        println!("{}", export::features_arg(&cfg));
    } else if profile {
        println!("{}", export::profile_arg(&cfg));
    } else if cmd {
        println!("{}", export::render_cargo_cmd(&cfg));
    } else {
        // default: print everything for inspection
        println!("features: {}", export::features_arg(&cfg));
        println!("profile:  {}", export::profile_arg(&cfg));
        println!("cmd:      {}", export::render_cargo_cmd(&cfg));
    }
    Ok(())
}

fn run_has_config(root: &Path) -> Result<()> {
    if config_path(root).exists() {
        Ok(())
    } else {
        std::process::exit(1);
    }
}

fn run_load(root: &Path, name: &str) -> Result<()> {
    let src = profiles_dir(root).join(format!("{name}.config"));
    if !src.exists() {
        anyhow::bail!("preset not found: {}", src.display());
    }
    let dst = config_path(root);
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(&src, &dst)?;
    println!("✓ loaded preset `{name}` → {}", dst.display());
    Ok(())
}

fn run_tui(root: &Path) -> Result<()> {
    let mpath = manifest_path(root);
    if !mpath.exists() {
        println!(
            "manifest not found at {} — running `init` first...",
            mpath.display()
        );
        run_init(root)?;
    }
    let manifest = FeatureManifest::load(&mpath)?;
    let mut cfg = load_config_or_default(root, &manifest)?;
    nemesis_build_config::tui::run(&manifest, &mut cfg, &config_path(root))?;
    Ok(())
}

/// Subcommand → command dispatch (S12b batch: extracted from `main` so each
/// arm is reachable from unit tests without re-parsing argv; `None` = no
/// subcommand → TUI).
fn dispatch(cmd: Option<Cmd>, root: &Path) -> Result<()> {
    match cmd {
        None => run_tui(root),
        Some(Cmd::Init) => run_init(root),
        Some(Cmd::Check) => run_check(root),
        Some(Cmd::List) => run_list(root),
        Some(Cmd::Export {
            features,
            profile,
            cmd,
            frontend_env,
        }) => run_export(root, features, profile, cmd, frontend_env),
        Some(Cmd::HasConfig) => run_has_config(root),
        Some(Cmd::Load { name }) => run_load(root, &name),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = cli.root.canonicalize().unwrap_or_else(|_| cli.root.clone());
    dispatch(cli.cmd, &root)
}

#[cfg(test)]
mod bridge_script_tests;
#[cfg(test)]
mod default_sync_tests;
#[cfg(test)]
mod mirror_sync_tests;
#[cfg(test)]
mod preset_tests;
#[cfg(test)]
mod s12b_tests;
#[cfg(test)]
mod w5d_tests;
