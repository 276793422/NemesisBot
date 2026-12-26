//! bot 资产锚定根（BUG-20261226-027）访问器语义回归。
//!
//! 两根分离的结构契约：`workspace` = 执行根（围栏/fs watcher/AGENTS.md
//! 水合/hooks 脚本 project_dir），`asset_workspace` = bot 自有持久资产落
//! 位根（审批台账 tasks.db / turn WAL / state/ / config 副本族 /
//! checkpoint / todo 会话态 / bot_artifacts_root / MCP 回图根）。空值回退
//! 链保证既有构造点（gateway / run / skills / agent / 集群 / 测试字面量）
//! 行为逐字节不变；ACP 装配显式锚 bot home workspace。

use crate::agent_factory::SharedResources;
use std::path::PathBuf;

fn temp_home(tag: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "asset-root-tests-{}-{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&base).expect("create temp home");
    base
}

// 空 asset + 空 workspace → 双层回退 <home>/workspace（gateway canonical
// 布局显式写出 workspace 的旧构造点不受影响；依赖回退的测试字面量同值）。
#[test]
fn empty_asset_and_workspace_fall_back_to_home_layout() {
    let home = temp_home("fallback");
    let shared = SharedResources {
        home: home.clone(),
        ..Default::default()
    };
    let expected = home.join("workspace");
    assert_eq!(shared.workspace_dir(), expected);
    assert_eq!(shared.asset_workspace_dir(), expected, "资产根回退执行根");
}

// 空 asset + 显式 workspace（headless run --workspace DIR 形态）→ 资产根
// 跟随执行根 = 显式指定目录即 bot 域（headless 语义：--workspace 是用户
// 显意志，与 BUG-20261212-108「run --workspace 下与围栏/根锚同一工作区
// 概念」一致）。
#[test]
fn empty_asset_follows_explicit_workspace() {
    let home = temp_home("run-shape");
    let ws = temp_home("run-ws");
    let shared = SharedResources {
        home,
        workspace: ws.clone(),
        ..Default::default()
    };
    assert_eq!(shared.workspace_dir(), ws);
    assert_eq!(shared.asset_workspace_dir(), ws);
}

// ACP 形态：asset 显式锚 bot home workspace，workspace 是编辑器 cwd——
// 两根分离且各自成立（本修复的结构契约：执行语义位点读 workspace_dir，
// bot 资产位点读 asset_workspace_dir）。
#[test]
fn acp_shape_roots_diverge() {
    let home = temp_home("acp-home");
    let editor_cwd = temp_home("acp-editor-cwd");
    let bot_ws = home.join("workspace");
    let shared = SharedResources {
        home: home.clone(),
        workspace: editor_cwd.clone(),
        asset_workspace: bot_ws.clone(),
        ..Default::default()
    };
    assert_eq!(shared.workspace_dir(), editor_cwd, "执行根 = 编辑器 cwd");
    assert_eq!(
        shared.asset_workspace_dir(),
        bot_ws,
        "资产根 = bot home workspace"
    );
}

// 资产根覆盖优先于执行根（asset 非空时 workspace 即使缺席也不参与解析）。
#[test]
fn asset_override_wins_over_workspace_fallback() {
    let home = temp_home("override");
    let asset = temp_home("asset-root");
    let shared = SharedResources {
        home: home.clone(),
        asset_workspace: asset.clone(),
        ..Default::default()
    };
    assert_eq!(shared.workspace_dir(), home.join("workspace"));
    assert_eq!(shared.asset_workspace_dir(), asset);
}
