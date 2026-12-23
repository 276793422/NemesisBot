//! （多模态 goal 2026-09-03）：Dashboard 图片上传端点 + uploads 暂存目录
//! TTL 清扫。
//!
//! `POST /api/upload/image`（走现有 Dashboard 鉴权，`X-Auth-Token` 约定同
//! `/api/internal`）：raw body + `?name=<原始文件名>` → 白名单扩展名 + 25MB
//! 上限 + magic byte 三道校验 → 落 `{workspace}/uploads/`（路径唯一依据
//! `nemesis_path::resolve_uploads_dir_in_workspace`）→ 返回 `{id, path,
//! size}`。写后即落盘（`std::fs::write` 关 fd 即 flush，纪律 4）。
//!
//! uploads 是 **temp 语义**：[`sweep_uploads_older_than`] 按 mtime 清 7 天
//! 旧文件（gateway 启动 + 周期，照 task_result_store 惯例）；用户点名路径
//! / 历史引用是绝对路径，文件被清扫后水合诚实降级 `[图片已失效]`，不受
//! 清扫逻辑影响。
//!
//! 协议取舍：只收 raw body（`?name=` 带扩展名），不收 multipart——前端
//! `fetch(url, {method:'POST', body: file})` 天然就是 raw body，multipart
//! 需要额外 axum feature 与解析层而无收益。

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Json;
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// 上传体大小上限（与 / 水合验真的 `MAX_IMAGE_BYTES` 同一真相源）。
pub use nemesis_agent::image_path_detector::MAX_IMAGE_BYTES as UPLOAD_MAX_BYTES;

/// 路由层的 body 硬上限：25MB 有效载荷 + 1MB 余量（超限 axum 直接 413，
/// 不会把字节读进内存）。
pub const UPLOAD_BODY_LIMIT_BYTES: usize = 26 * 1024 * 1024;

/// uploads 暂存目录的 TTL（temp 语义，照 task_result_store 7 天惯例）。
pub const UPLOADS_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

/// `POST /api/upload/image` — 上传一张图片，落盘 uploads，返回 `{id, path, size}`。
///
/// 校验序（任一失败即拒绝，不落盘）：
/// 1. `X-Auth-Token`（空 token 配置 = 鉴权可选，同 `/api/internal` 约定）；
/// 2. `?name=` 白名单扩展名（png/jpg/jpeg/webp/gif，复用检测器真相源）；
/// 3. ≤25MB（`MAX_IMAGE_BYTES`）；
/// 4. magic byte 嗅探（复用 `sniff_magic`，防文本伪装.png）；落盘扩展名
///    按**内容**定（`ext_from_magic`，F-C ——`?name=` 只过协议门，
///    content/type 不失配）。
pub async fn handle_upload_image(
    State(state): State<std::sync::Arc<crate::api_handlers::AppState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    // 1) Dashboard 鉴权（与 workflow REST 端点同约定）。
    let token = headers
        .get("X-Auth-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !crate::api_handlers::verify_token(token, &state.auth_token) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        ));
    }

    // 2) 扩展名白名单（从 ?name= 抠；无 name 或非白名单 → 400）。
    //    注意这只是**协议门**——落盘扩展名最终按内容定（见步骤 4 F-C）。
    let name = params.get("name").cloned().unwrap_or_default();
    if !nemesis_agent::image_path_detector::has_image_extension(&name) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "unsupported_extension",
                "message": format!(
                    "仅支持 png/jpg/jpeg/webp/gif（收到 name={:?}）",
                    name
                ),
            })),
        ));
    }
    // 落盘扩展名不再取自 name——`has_image_extension` 上面已把过协议门。

    // 3) 大小上限。
    if body.len() as u64 > UPLOAD_MAX_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({
                "error": "too_large",
                "message": format!(
                    "图片超过 25MB 上限（{} 字节）；不做前端压缩，请缩小后重试",
                    body.len()
                ),
                "size": body.len(),
            })),
        ));
    }

    // 4) magic byte（落盘前嗅探；与水合验真的真相源同一张签名表）。
    // F-C（四轮盲审）：落盘扩展名按**内容**定（ext_from_magic），
    // 不信 `?name=` 的声明——JPEG 字节命名.png 会以.png 落盘，下游水合
    // 按扩展名定 media_type 时 content/type 失配。嗅探失败（非图片字节）
    // 照旧 415 拒绝、不落盘。
    let ext = match nemesis_agent::image_path_detector::ext_from_magic(&body) {
        Some(ext) => ext.to_string(),
        None => {
            return Err((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                Json(serde_json::json!({
                    "error": "not_an_image",
                    "message": "文件内容不是图片（magic byte 校验失败）",
                })),
            ));
        }
    };

    // 落盘：uploads/web_{millis}.{ext}。写后关 fd 即落盘（纪律 4）。
    // 会话资产区（2026-11-12）：可选 `?session_id=` —— 绑定会话落会话
    // home 的 uploads/（v3 typed 树 `agents/{类型}/{id}/home/uploads/`，
    // fork 随分支带走）；缺省落全局 workspace/uploads（存量行为零变化）。
    // 2026-11-16 污染修复：根恒主 workspace。项目会话的资产区不再锚
    // 项目目录（`agents/` 树落用户真实工作树是污染），上传落点与
    // 分配/消费五处同源——session_homes_root 单点裁决在 agent 侧，
    // web 侧等价物 = default_path_manager().workspace()。
    let workspace = nemesis_path::default_path_manager().workspace();
    let uploads_dir = params
        .get("session_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(|sid| {
            let session_key = format!(
                "{}{}",
                WEB_SESSION_KEY_PREFIX,
                nemesis_agent::session::SessionStore::sanitize_session_id(sid)
            );
            nemesis_agent::session_home::resolve_session_home(&workspace, &session_key)
                .map(|h| nemesis_path::resolve_uploads_dir_in_home(&h))
        })
        .unwrap_or_else(|| nemesis_path::resolve_uploads_dir_in_workspace(&workspace));
    // id：web_{millis}_{seq:04x}.{ext}（二次回归 SUS-2：同一毫秒
    // 并发上传只靠 millis 会碰撞互覆，补进程内原子序号；前端只持 id 不解析
    // 格式，resolve_media_ref 裸文件名校验兼容）。
    static UPLOAD_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = UPLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!(
        "web_{}_{:04x}.{}",
        chrono::Utc::now().timestamp_millis(),
        seq & 0xffff,
        ext
    );
    // BUG-20261208-056：25MB 图片落盘（mkdir+write）是同步盘 IO（AV 扫描
    // /慢盘放大卡顿），移出 async worker 线程——同文件清扫臂同纪律先例。
    let body_len = body.len();
    let dest = tokio::task::spawn_blocking({
        let id = id.clone();
        move || -> Result<std::path::PathBuf, (StatusCode, Json<serde_json::Value>)> {
            if let Err(e) = std::fs::create_dir_all(&uploads_dir) {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": "upload_dir_create_failed",
                        "message": format!("创建 uploads 目录失败: {}", e),
                    })),
                ));
            }
            let dest = uploads_dir.join(&id);
            if let Err(e) = std::fs::write(&dest, &body) {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": "write_failed",
                        "message": format!("写入上传文件失败: {}", e),
                    })),
                ));
            }
            Ok(dest)
        }
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "upload_task_failed",
                "message": "上传写盘任务失败",
            })),
        )
    })??;

    tracing::info!(
        file = %dest.display(),
        size = body_len,
        "[Upload] image stored"
    );

    Ok(Json(serde_json::json!({
        "id": id,
        "path": dest.to_string_lossy(),
        "size": body_len,
    })))
}

/// 解析 WSAPI `chat.send` media 项：`{id}` → uploads 内的文件（id 只允许
/// 裸文件名，防路径穿越）；`{path}` → 原样引用（用户点名路径语义，附加
/// 时照常过安全管线）。返回本地路径字符串；解析失败返回 None（调用方诚实
/// 注记）。
///
/// 会话资产区（2026-11-12）：`{id}` 解析 = 会话 home/uploads 优先（新链路
/// 上传端点带 `?session_id=` 落会话资产区）→ 全局 uploads 兜底（存量上传
/// / 未绑定会话）。双向兼容：落哪层都能解析回来。
/// 2026-11-16 污染修复：home 解析根恒主 workspace——项目会话资产区不再
/// 锚项目目录，上传落点/解析点同根（sessions.create / upload 端点 /
/// admission / hydrate / fork 同源）。
pub fn resolve_media_ref(item: &serde_json::Value, session_key: Option<&str>) -> Option<String> {
    if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
        let id = id.trim();
        // 裸文件名白名单：字母数字 + `_` `-` `.`，拒绝分隔符与 `..`。
        if id.is_empty()
            || id.contains('/')
            || id.contains('\\')
            || id.contains("..")
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
        {
            return None;
        }
        if let Some(key) = session_key {
            let root = nemesis_path::default_path_manager().workspace();
            if let Some(home) = nemesis_agent::session_home::resolve_session_home(&root, key) {
                let dest = nemesis_path::resolve_uploads_dir_in_home(&home).join(id);
                if dest.is_file() {
                    return Some(dest.to_string_lossy().into_owned());
                }
            }
        }
        let uploads_dir = nemesis_path::resolve_uploads_dir_in_workspace(
            &nemesis_path::default_path_manager().workspace(),
        );
        let dest = uploads_dir.join(id);
        return dest.is_file().then(|| dest.to_string_lossy().into_owned());
    }
    if let Some(path) = item.get("path").and_then(|v| v.as_str()) {
        let path = path.trim();
        return (!path.is_empty()).then(|| path.to_string());
    }
    // {url} 直通（BUG-20261222-017）：media 三形态 {id}|{path}|http(s) URL
    // 的第三形态（设计拍板：URL 类 media bot 侧拉取，SSRF 闸在 admission
    // 层 fetch_url_media）。此前 url 形态在此落到 None → WS 层注记
    // 「附件无效或已过期」，documented 的 URL 引用预取（T9）在唯一客户端
    // 入口成为死路径。http/非 http 的分类单一真相源在 attach 层
    // （is_http_url），本层不做 scheme 判断——与 path 形态同哲学：非空
    // 原样直通。
    if let Some(url) = item.get("url").and_then(|v| v.as_str()) {
        let url = url.trim();
        return (!url.is_empty()).then(|| url.to_string());
    }
    None
}

/// uploads TTL 清扫：删除 uploads 目录下 mtime 早于 `max_age` 的文件。
/// 返回删除数；目录不存在 = 0（首扫前无 uploads 属正常态）。
pub fn sweep_uploads_older_than(uploads_dir: &std::path::Path, max_age: Duration) -> usize {
    let cutoff = std::time::SystemTime::now()
        .checked_sub(max_age)
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    // BUG-20261127-037：根位链接守卫——uploads_dir 本身是 junction/symlink
    // 时 read_dir 会穿透链接枚举外部真实文件并按 TTL 删除（BUG-20261127-033
    // 同威胁模型在会话 home 树枚举臂的漏网）。链接根 = 整目录跳过（读取
    // 失败按不可信处理，行为与目录缺席一致返回 0）。
    if std::fs::symlink_metadata(uploads_dir)
        .map(|m| m.is_symlink())
        .unwrap_or(true)
    {
        return 0;
    }
    let mut removed = 0usize;
    let Ok(entries) = std::fs::read_dir(uploads_dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let expired = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|m| m < cutoff)
            .unwrap_or(false);
        // BUG-20261201-128 横扫同族：裸 remove「单发必胜」假设在 Windows
        // AV/索引器瞬时句柄下不成立（uploads 是刚写刚读的图片，正是高发
        // 形态）——fsutil 清理类变体退避重试吸收，耗尽内部 warn 留痕；
        // 残留交 6h 周期下一拍，静默跳过计数语义不变（is_ok → bool）。
        if expired && nemesis_utils::fsutil::remove_file_resilient(&path) {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::info!(
            dir = %uploads_dir.display(),
            removed,
            "[Upload] uploads TTL sweep"
        );
    }
    removed
}

/// Gateway 启动 + 周期清扫入口：先扫一次，再每 6 小时扫一次（7 天 TTL 下
/// 频率远超需要，只是兜底进程常驻场景）。会话资产区（2026-11-12）：全局
/// workspace/uploads 之外，逐一扫各会话 home/uploads——同一 TTL 语义。
/// 枚举两臂（v3 批次 6）：类型段两层 `agents/{类型}/{id}/home/uploads`
/// （写侧 resolve_session_home 定形落点）+ 老扁平位
/// `agents/{id}/home/uploads` 照扫（存量）。资产区根恒主 workspace
/// （2026-11-16 污染修复，与分配/消费五处同源）；各注册项目目录树仅存量
/// 兜底照扫（2026-11-12~16 窗口的旧家）。目录列表每轮重枚举（运行期新建
/// 的会话 home 也要进清扫；每 6h 一次的枚举成本可忽略）。
///
/// `shutdown` = gateway 终态令牌（runtime.rs 传
/// `shutdown::terminal_cancel_token().clone()`）。BUG-20261119-208：本循环
/// 是 BUG-20261115-023 停机家族的 nemesis-web 侧漏网成员（023 横扫只扫了
/// nemesisbot crate）——裸 timer park 无停机臂，gateway Step 24
/// `cancel_terminal_tasks()` 后五个已收口循环退出了，本循环还会在 6h park
/// 上继续活着并在排空窗内做 FS 清扫。等待点换装同族契约：前置
/// `is_cancelled` 检查（预取消零工作）+ select 令牌优先于 tick（取消后
/// 确定性退出，不 re-park）。
/// 返回任务 JoinHandle（生产调用点丢弃 = detach，令牌承担停机收口；
/// 测试用 join 断言退出时序）。
pub fn spawn_uploads_sweeper(
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let workspace = nemesis_path::default_path_manager().workspace();
        loop {
            // 前置取消检查：收口语义优先于最后一拍工作量（预取消形态连
            // 目录枚举都不做）。
            if shutdown.is_cancelled() {
                break;
            }
            let mut dirs: Vec<PathBuf> =
                vec![nemesis_path::resolve_uploads_dir_in_workspace(&workspace)];
            // 主 workspace 的会话 home 树 + 各注册项目目录树（资产区根恒
            // 主 workspace，2026-11-16 污染修复；项目目录仅存量兜底照扫）。
            // 项目未装配/注册表损坏 = 静默跳过（清扫是兜底维护，不报警）。
            let mut roots: Vec<PathBuf> = vec![workspace.clone()];
            if let Some(bridge) = crate::handlers::projects::projects_bridge() {
                roots.extend(
                    bridge
                        .list()
                        .iter()
                        .filter_map(|p| p.path.parse::<PathBuf>().ok()),
                );
            }
            for root in &roots {
                let agents_root = nemesis_path::resolve_agents_root_in_workspace(root);
                let Ok(entries) = std::fs::read_dir(&agents_root) else {
                    continue;
                };
                // 有序消费 read_dir（遍历序是平台实现细节；清扫结果与顺序
                // 无关，排序让行为可复现）。枚举三臂：类型段两层
                // `agents/{类型}/{id}/home/uploads` + 实体段两层
                // `agents/agent/{id}/home/uploads`（2026-11-30 实体 home
                // 收口）+ 老扁平位 `agents/{id}/home/uploads` 照扫。段名与
                // 叶子一律取 nemesis-path 词表（形状知识单点）。
                // BUG-20261127-037：链接条目整树跳过（BUG-20261127-033 同款
                // 守卫纪律，「不确定的东西不动」）——agents/<x> 本身是
                // junction，或中间层/`home` 是 junction 时，派生路径
                // …/home/uploads 会穿透链接枚举外部真实文件并按 TTL 删除
                // （数据破坏面）。file_type/symlink_metadata 均非跟随；
                // 读取失败按不可信处理（跳过，不降级为清扫）。
                let mut names: Vec<String> = entries
                    .flatten()
                    .filter(|e| !e.file_type().map(|ft| ft.is_symlink()).unwrap_or(true))
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect();
                names.sort();
                let mut homes: Vec<PathBuf> = Vec::new();
                for name in &names {
                    let first = agents_root.join(name);
                    if nemesis_path::session_kind::is_valid_type_segment(name)
                        || name == nemesis_path::ENTITY_SEGMENT
                    {
                        let Ok(ids) = std::fs::read_dir(&first) else {
                            continue;
                        };
                        let mut id_names: Vec<String> = ids
                            .flatten()
                            .filter(|e| !e.file_type().map(|ft| ft.is_symlink()).unwrap_or(true))
                            .filter_map(|e| e.file_name().into_string().ok())
                            .collect();
                        id_names.sort();
                        homes.extend(id_names.iter().filter_map(|id| {
                            let home = first.join(id).join(nemesis_path::HOME_SEGMENT);
                            let linked = std::fs::symlink_metadata(&home)
                                .map(|m| m.is_symlink())
                                .unwrap_or(true);
                            (!linked).then(|| nemesis_path::resolve_uploads_dir_in_home(&home))
                        }));
                    } else {
                        let home = first.join(nemesis_path::HOME_SEGMENT);
                        let linked = std::fs::symlink_metadata(&home)
                            .map(|m| m.is_symlink())
                            .unwrap_or(true);
                        if !linked {
                            homes.push(nemesis_path::resolve_uploads_dir_in_home(&home));
                        }
                    }
                }
                homes.sort();
                dirs.extend(homes);
            }
            // BUG-20261201-128：清扫臂换装 spawn_blocking——删除臂换韧性
            // 重试后，退避 sleep（最坏 ~4.4s/文件）不得占用 async worker
            // （BUG-20261106-024 同款纪律）；顺序逐目录 await，行为不变。
            for dir in &dirs {
                let d = dir.clone();
                let _ =
                    tokio::task::spawn_blocking(move || sweep_uploads_older_than(&d, UPLOADS_TTL))
                        .await;
            }
            let mut interval = tokio::time::interval(Duration::from_secs(6 * 3600));
            interval.tick().await; // 首 tick 立即返回，跳过（启动已扫过）
            // BUG-20261119-208：等待点换装——令牌取消优先于 6h park，取消后
            // 确定性退出（裸 park 跨停机排空窗 = BUG-20261115-023 家族形态）。
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {}
            }
        }
    })
}

#[cfg(test)]
mod tests;

// AGT 覆盖率批次：uploads 目录创建失败 500、成功落盘的
// 日志字段求值（最小 INFO subscriber）、sweep 的目录项跳过 + removed 日志。
// 豁免（写盘失败竞态 dest + 6h 周期臂）见 agt_tests 文件头注。
#[cfg(test)]
mod agt_tests;
