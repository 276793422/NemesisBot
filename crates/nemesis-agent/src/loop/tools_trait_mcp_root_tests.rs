//! （BUG-20261217-035）MCP 回图落盘根决策矩阵：显式产物根（统一注册面
//! 传主 workspace）优先 → 边界根回落 → 双缺席 None（旧占位行为）。
//! 项目 loop 边界根 = 用户项目目录，sink 只认边界根 = 回图落 `<项目>/temp/mcp/`
//! ——污染用户真实工作树且该位无 uploads/temp 清扫覆盖（无限累积），
//! 与 bot_artifacts_root 裁决（screen_capture/desktop_automation/web_fetch
//! spill「项目 loop 锚主 workspace」同批先例）同族。本文件钉「根从哪来」；
//! sink 本体落盘形态（{root}/temp/mcp/ 内容寻址、magic/mime/尺寸闸）由
//! tools_trait_cov_tests 钉。装配接线 = 统一注册面单点（agent_factory/
//! shared.rs enable_mcp_reload_with_image_root 传 workspace_dir），折回该
//! 行不影响本文件（helper 矩阵测试钉谓词，装配为单行常量传参，diff 可审）。

use super::*;
use tempfile::TempDir;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

// 修复臂：项目 loop 形态——显式根（主 workspace）压过边界根（用户项目
// 目录）；决策结果与项目目录彻底无关。
#[test]
fn explicit_artifacts_root_wins_over_project_boundary() {
    let main_ws = std::path::Path::new("/main/ws");
    let project = std::path::Path::new("/user/project");
    let root = resolve_mcp_image_root(Some(main_ws), Some(project)).unwrap();
    assert_eq!(root, main_ws, "显式产物根必须压过边界根");
    assert!(
        !root.starts_with(project),
        "决策结果与项目目录无关: {root:?}"
    );
}

// 主 loop 形态（显式根缺席，统一面 None 透传旧行为）：边界根回落——
// 边界根本来就是主 workspace，行为零变化。
#[test]
fn explicit_none_falls_back_to_boundary_root() {
    let ws = std::path::Path::new("/main/ws");
    assert_eq!(
        resolve_mcp_image_root(None, Some(ws)).as_deref(),
        Some(ws),
        "无显式根 = 边界根回落（主 loop 旧形态不变）"
    );
}

// standalone/测试构造时序：双缺席 = None = 旧占位行为（sink 不构造）。
#[test]
fn both_absent_yields_none_placeholder_form() {
    assert!(
        resolve_mcp_image_root(None, None).is_none(),
        "双缺席必须 None（旧占位行为，零回归）"
    );
}

// 显式根在场 + 边界缺席（组装时序窗口）：显式根照常生效。
#[test]
fn explicit_root_stands_alone_without_boundary() {
    let main_ws = std::path::Path::new("/main/ws");
    assert_eq!(
        resolve_mcp_image_root(Some(main_ws), None).as_deref(),
        Some(main_ws)
    );
}

// 组合效果面：resolve 决策 + sink 本体的真实落盘——项目形态下产物落在
// 主 workspace temp/mcp/，项目目录（边界根）零落笔。
#[test]
fn composition_sink_lands_in_artifacts_root_not_project_boundary() {
    let main_ws = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let sink = mcp_image_sink_for_root(resolve_mcp_image_root(
        Some(main_ws.path()),
        Some(proj.path()),
    ))
    .expect("显式根在场 → sink 必构造");
    let saved = sink("image/png", &PNG_MAGIC).expect("sink 应落盘");
    let p = std::path::PathBuf::from(&saved);
    assert!(
        p.starts_with(main_ws.path().join("temp").join("mcp")),
        "回图产物应落主 workspace temp/mcp/: {p:?}"
    );
    assert!(
        !proj.path().join("temp").exists(),
        "项目目录（边界根）零落笔——回图不得污染用户工作树"
    );
    assert_eq!(std::fs::read(&p).unwrap(), PNG_MAGIC, "字节原样");
}
