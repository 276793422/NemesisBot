//! （BUG-20261217-034）read_image 超限降采样产物目录锚定回归。
//!
//! 旧形态从 `WorkspaceBoundary.root` 派生 uploads 目录：项目 loop 边界根 =
//! **用户项目目录** → 降采样产物落 `<项目>/uploads/`——污染用户真实工作树
//! （违反 2026-11-16 会话资产区裁决，read_image 是「分配/消费同源」族漏网的
//! 第六消费点），且 uploads TTL 清扫不扫该位（产物无限累积）、fork 不携带
//! （分叉会话丢工具轮图片上下文，hydrate 回落查不到）。修复 = 会话资产区
//! 锚定：会话 home uploads 优先 → 主 workspace 全局 uploads 回落，与
//! admission 附加侧 / web upload 侧同源；base = path 单例 workspace（loop 侧
//! session_homes_root 的等价形态，web upload.rs 同款先例）。本文件钉死：
//! - 绑定会话 + 项目形态边界根 → 产物落会话 home uploads（绝不落边界根）；
//! - 未绑定会话 → 回落主 workspace 全局 uploads（不落边界根）；
//! - 无边界形态（基线/测试装配）诚实报错不变（不静默启用降采样）。
//!
//! fixture 技巧：合法小 PNG（noise 64x48）+ >25MB 零字节尾巴——verify()
//! magic/大小过闸，PNG 解码停在 IEND（尾巴忽略），免合成真实 25MB 像素
//! （image_downscale/tests.rs 的 Limits 注入手法在工具层不可用：execute 走
//! DEFAULT_LIMITS）。产物目录断言经 nemesis-path 公式函数（单一真相源）。

use super::*;
use tempfile::TempDir;

/// 合法小 PNG（确定性噪声 64x48）+ 27MB 零字节尾巴：总计 > 25MB
/// 触发 TooLarge；解码只见 IEND 前的有效流。
#[cfg(feature = "image-process")]
fn oversized_png_bytes() -> Vec<u8> {
    let mut img = image::RgbImage::new(64, 48);
    let mut state: u64 = 0x9E3779B97F4A7C15;
    for px in img.pixels_mut() {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let b = (state >> 33) as u8;
        *px = image::Rgb([b, b.wrapping_mul(7), b.wrapping_mul(13)]);
    }
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    png.extend(std::iter::repeat_n(0u8, 27 * 1024 * 1024));
    png
}

/// 项目形态边界根（root=用户项目目录、restrict=true，spec.rs 项目 loop 同款）。
fn project_boundary(root: std::path::PathBuf) -> Arc<WorkspaceBoundary> {
    Arc::new(WorkspaceBoundary {
        root,
        restrict: true,
        extra_roots: Vec::new(),
        read_extra_roots: Vec::new(),
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
    })
}

/// 项目目录内放超限图（模拟用户项目里的素材文件）。
#[cfg(feature = "image-process")]
fn write_oversized_fixture(proj: &TempDir) -> std::path::PathBuf {
    let assets = proj.path().join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    let big = assets.join("big.png");
    std::fs::write(&big, oversized_png_bytes()).unwrap();
    big
}

fn list_jpg_products(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("down_") && n.ends_with(".jpg"))
                    .unwrap_or(false)
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

// 核心 RED：绑定会话 + 项目形态边界根——产物必须落**会话 home uploads**
//（主 workspace agents 树，TTL 清扫覆盖 / fork 携带），绝不落边界根
//（用户项目目录）。
#[cfg(feature = "image-process")]
#[tokio::test]
async fn oversized_product_lands_in_session_home_not_project_root() {
    let proj = TempDir::new().unwrap();
    let big = write_oversized_fixture(&proj);

    let base = nemesis_path::default_path_manager().workspace();
    let key = format!("test:rimhome:{}", uuid::Uuid::new_v4().simple());
    crate::session_home::assign_session_home(&base, &key).unwrap();

    let tool = ReadImageTool::with_boundary(project_boundary(proj.path().to_path_buf()));
    let ctx = RequestContext::new("web", "chat1", "user1", &key);
    let args = serde_json::json!({ "path": big.to_string_lossy() }).to_string();
    let result = tool.execute(&args, &ctx).await;
    assert!(
        result.is_ok(),
        "超限图应降采样成功: {result:?}（fixture 自身失效须先查）"
    );

    // 效果面：项目目录（边界根）零污染。
    assert!(
        !proj.path().join("uploads").exists(),
        "降采样产物不得落项目目录（边界根）：read_image 是会话资产区裁决族的第六消费点"
    );

    // 产物在会话 home uploads（公式函数解析，不手拼路径）。
    let home = crate::session_home::resolve_session_home(&base, &key).unwrap();
    let uploads = nemesis_path::resolve_uploads_dir_in_home(&home);
    let products = list_jpg_products(&uploads);
    assert_eq!(
        products.len(),
        1,
        "产物应恰一个且落会话 home uploads {}: {:?}",
        uploads.display(),
        products
    );

    // 工具图片槽 = 产物路径（随 tool 轮落史的接线面）。
    let imgs = ctx.take_tool_images();
    assert_eq!(imgs.len(), 1, "tool_images 槽应恰一产物路径: {imgs:?}");
    assert_eq!(
        std::path::Path::new(&imgs[0]).parent(),
        Some(uploads.as_path()),
        "槽内路径应指向会话 home uploads 产物"
    );
}

// 回落臂：未绑定会话 → 主 workspace 全局 uploads（与 admission 未绑定臂
// 同语义）；同样不落边界根。
#[cfg(feature = "image-process")]
#[tokio::test]
async fn oversized_product_unbound_session_falls_back_to_global_uploads() {
    let proj = TempDir::new().unwrap();
    let big = write_oversized_fixture(&proj);

    let base = nemesis_path::default_path_manager().workspace();
    let key = format!("test:rimfall:{}", uuid::Uuid::new_v4().simple());

    let tool = ReadImageTool::with_boundary(project_boundary(proj.path().to_path_buf()));
    let ctx = RequestContext::new("web", "chat1", "user1", &key);
    let args = serde_json::json!({ "path": big.to_string_lossy() }).to_string();
    let result = tool.execute(&args, &ctx).await;
    assert!(
        result.is_ok(),
        "未绑定会话超限图应走全局 uploads 回落: {result:?}"
    );

    assert!(
        !proj.path().join("uploads").exists(),
        "回落臂同样不得落项目目录（边界根）"
    );

    let uploads = nemesis_path::resolve_uploads_dir_in_workspace(&base);
    let products = list_jpg_products(&uploads);
    assert!(
        !products.is_empty(),
        "回落产物应落主 workspace 全局 uploads {}",
        uploads.display()
    );
    let imgs = ctx.take_tool_images();
    assert!(!imgs.is_empty());
    assert_eq!(
        std::path::Path::new(&imgs[0]).parent(),
        Some(uploads.as_path()),
        "回落臂槽内路径应指向全局 uploads"
    );
}

// 基线形态（无边界——基线注册/测试装配）：诚实报错不变，不静默启用降采样
//（ TooLarge + uploads_dir=None → Keep 臂的原拒绝文案）。
#[cfg(feature = "image-process")]
#[tokio::test]
async fn no_boundary_baseline_form_keeps_honest_error() {
    let proj = TempDir::new().unwrap();
    let big = write_oversized_fixture(&proj);

    let tool = ReadImageTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "test:rimbase");
    let args = serde_json::json!({ "path": big.to_string_lossy() }).to_string();
    let result = tool.execute(&args, &ctx).await;
    let err = result.expect_err("基线形态（无 uploads 根）应诚实报错");
    assert!(
        err.contains("downscale"),
        "诚实报错文案应指向无降采样管线: {err}"
    );
    assert!(
        ctx.take_tool_images().is_empty(),
        "报错臂不得把任何路径塞进图片槽"
    );
}

// ---------------------------------------------------------------------------
// resolve_tool_uploads_dir 决策矩阵（纯解析面，不依赖 image-process）：
// 绑定 → home uploads；未绑定 → 全局 uploads；两臂都锚 base、与边界根无关。
// ---------------------------------------------------------------------------

#[test]
fn resolve_tool_uploads_dir_bound_session_goes_home() {
    let base = nemesis_path::default_path_manager().workspace();
    let key = format!("test:rimmatrix:{}", uuid::Uuid::new_v4().simple());
    crate::session_home::assign_session_home(&base, &key).unwrap();

    let proj = TempDir::new().unwrap();
    let dir = resolve_tool_uploads_dir(&base, &key);
    let home = crate::session_home::resolve_session_home(&base, &key).unwrap();
    assert_eq!(dir, nemesis_path::resolve_uploads_dir_in_home(&home));
    assert!(
        !dir.starts_with(proj.path()),
        "解析结果与任意项目目录无关: {}",
        dir.display()
    );
}

#[test]
fn resolve_tool_uploads_dir_unbound_session_falls_back_to_global() {
    let base = nemesis_path::default_path_manager().workspace();
    let never = format!("test:rimmatrix:{}", uuid::Uuid::new_v4().simple());
    let dir = resolve_tool_uploads_dir(&base, &never);
    assert_eq!(dir, nemesis_path::resolve_uploads_dir_in_workspace(&base));
}
