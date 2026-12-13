//! Swarm：`board_asset` 工具——cluster agent 的资产拉取 /
//! 发布执行者。判据「worker HTTP 拉取 → sha256 校验 → 本地文件可用」
//! 与其反向对称（worker 产物登记 + 签发引用束回贴线程）都落在这里。
//!
//! 自包含设计：只需 workspace 路径（集群句柄可选注入，见下）。fetch 是
//! 两路兜底：HTTP 直连（bundle.node_url）→ 连接级失败时集群 RPC 分块
//! 拉取（board_asset_rpc 的 asset.meta/asset.chunk，需 bundle.node_id +
//! 集群句柄）；publish 自己 open BoardStore（SQLite WAL 多连接安全，与
//! CLI 同款模式）+ 幂等加载资产密钥（gateway 启动时写同文件）+ 读
//! gateway bind 后落盘的 `<workspace>/config/asset_node_url.txt`（跨进程
//! 一致的对外基址）。注册面：**仅 cluster agent**（master 本尊有
//! filesystem 工具且 gateway 就在本地，主 agent 同理不装）。
//!
//! SSRF 闸：集群互拉本来就是内网地址，默认 `block_private_ips` 会把
//! 场景全拦——这里定制宽松 config（放行内网/回环），**云 metadata
//! 端点照拦**（169.254.169.254 与集群网段无关，没有放行理由）。
//! security feature 关掉的裁剪构建没有 guard，跳过校验（该构建本就无
//! 安全管线，语义一致）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nemesis_agent::context::RequestContext;
use nemesis_cluster::cluster::Cluster;

/// 工具注册名。
pub const TOOL_NAME: &str = "board_asset";

/// publish 单文件上限（1 GiB）。资产走 HTTP 全内存中转（提供方与消费方
/// 都是），超大树形物应走压缩包或外部存储，不进看板资产面。
pub const MAX_PUBLISH_BYTES: u64 = 1024 * 1024 * 1024;

/// fetch 单文件上限 = publish 帽（BUG-20261130-082）：资产登记表的合法
/// 全体以 publish（≤`MAX_PUBLISH_BYTES`）与派发侧交付文本（≤64KB 内联
/// 闸，超限落资产的报告也远小于 1GiB）为界——超过 publish 帽的「资产」
/// 不可能合法存在，fetch 到它只能是恶意/失控远端。capped 下载是**全内存
/// 缓冲**（Content-Length 预检 + 流式硬帽都吃这个参数），传 `u64::MAX`
/// 等于双闸全关（pool 文档「不限（旧语义）」= 第 6 轮审计修掉的无界内存
/// 形态）——恶意 bundle 可把任意大响应灌进 RAM 直到 OOM 杀死 gateway。
/// 诚实报错好过无声吞下；评审取图路径（board_review_assets）另有更小的
/// `MAX_IMAGE_BYTES`。
pub const MAX_FETCH_BYTES: u64 = MAX_PUBLISH_BYTES;

/// RPC 兜底单块请求大小（服务端 asset.chunk 还有 1MiB 钳制，此处更小
/// ——块小 → 单次 RPC 失败重试代价小，16MB 帧上限下富余极大）。
pub const RPC_CHUNK_BYTES: u64 = 256 * 1024;

/// RPC 兜底整包上限（64 MiB）。RPC 是**兜底通路**不是主干：大资产应走
/// 同网段 HTTP（transfer 级速度）；跨网段真要搬大文件属于部署问题，
/// 诚实报错好过无声吞下（内存峰值 + 长时间占 RPC 帧）。
pub const MAX_RPC_FETCH_BYTES: u64 = 64 * 1024 * 1024;

/// asset.meta 超时（一次验签 + 查表 + stat，10s 富余）。
const ASSET_META_TIMEOUT: Duration = Duration::from_secs(10);
/// asset.chunk 超时（256KB 读盘 + base64 + 帧，30s 富余）。
const ASSET_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);

/// 崩溃孤儿 `.part` 陈旧闸（24h）。进行中的下载持续写盘刷新 mtime，
/// 任何合法下载（fetch ≤64MiB / publish ≤1GiB）都不会持有 .part 一天
/// 以上；超龄即进程崩溃/被杀窗口的残留（横扫四轮，2026-11-06）。
pub const PART_STALE_TTL: Duration = Duration::from_secs(24 * 3600);

/// board_asset 工具：从提供方节点拉取任务资产，或把本地文件发布为可
/// 分发的看板资产。
pub struct BoardAssetTool {
    workspace: PathBuf,
    /// 集群句柄（HTTP 直连不可达时的 RPC 分块兜底通路）。None = 仅 HTTP
    /// （旧装配形态 / 测试）；装配点 agent_factory 注入 cluster agent 的
    /// Arc<Cluster>。
    cluster: Option<Arc<Cluster>>,
    /// 会话资产区树根（恒主 workspace；装配点 cluster agent_factory 注入）。
    /// publish 相对路径优先锚调用方会话 home（generate_image 的产物位——
    /// 2026-11-12 会话资产区改造后绑定会话产物落
    /// `<homes_root>/agents/<类型树>/<id>/home`，worker 发布自己刚生成的
    /// 图像用相对路径即可命中），home 内无此文件回落 workspace 根（存量
    /// 行为不变）。None = 不做会话锚（旧装配形态 / 测试，纯 workspace 锚）。
    homes_root: Option<PathBuf>,
}

impl BoardAssetTool {
    pub fn new(workspace: PathBuf) -> Self {
        Self {
            workspace,
            cluster: None,
            homes_root: None,
        }
    }

    /// 注入集群句柄（HTTP 直连连接级失败时的 RPC 兜底）。
    pub fn with_cluster(mut self, cluster: Arc<Cluster>) -> Self {
        self.cluster = Some(cluster);
        self
    }

    /// 注入会话资产区树根（相对路径的会话 home 优先锚）。装配点恒传主
    /// workspace——与 generate_image 的 homes_root 同源。
    pub fn with_homes_root(mut self, root: PathBuf) -> Self {
        self.homes_root = Some(root);
        self
    }

    fn assets_dir(&self) -> PathBuf {
        nemesis_path::resolve_board_assets_dir_in_workspace(&self.workspace)
    }

    /// 本地资产缓存体检——对 assets 目录逐文件重算
    /// sha256 与登记表比对，漂移（磁盘损坏 / 手工改动 / 落定链中断）的
    /// 实体改名 `<ref>.corrupt` 隔离（不删——留证据；同 ref 再 fetch 会
    /// 覆盖重建），返回 (已核验数, 隔离数)。语义边界：`.part`/`.corrupt`
    /// 后缀与登记表外的文件不归本机制管（下载中间态 / 手工放置），跳过；
    /// board.db 缺席或 assets 目录缺席 = 无缓存常态 `Ok((0, 0))`，绝不
    /// 阻断启动。消费点唯一：gateway bind 后的后台体检（services.rs）。
    pub fn verify_cached_assets(&self) -> Result<(usize, usize), String> {
        let db_path = self.workspace.join("board").join("board.db");
        if !db_path.exists() {
            return Ok((0, 0));
        }
        let store = nemesis_board::BoardStore::open(&db_path, "NB")?;
        let assets_dir = self.assets_dir();
        let Ok(entries) = std::fs::read_dir(&assets_dir) else {
            return Ok((0, 0));
        };
        // 显式排序（CLAUDE.md diff 自检：read_dir 顺序是平台实现细节）。
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok().and_then(|e| e.file_name().into_string().ok()))
            .collect();
        names.sort();
        let mut checked = 0usize;
        let mut quarantined = 0usize;
        for name in names {
            if name.ends_with(".part") || name.ends_with(".corrupt") {
                continue;
            }
            let path = assets_dir.join(&name);
            if !path.is_file() {
                continue;
            }
            let Some(asset) = store.lookup_asset(&name)? else {
                continue;
            };
            // 单文件读失败（AV/索引器瞬时句柄是常态不是异常）= warn + 本轮
            // 跳过该文件，不中止整个体检——`?` 上抛会让一次瞬时占用把本轮
            // 源头侧防线整个跳掉（下轮启动才有机会重试）。DB 级错误仍 `?`
            // 上抛（系统性故障，诚实 skip 整轮）。
            let Ok(actual) = nemesis_board::sha256_file(&path) else {
                tracing::warn!(
                    "[board_asset] cached asset `{name}` unreadable this round — skipped, retry on next startup"
                );
                continue;
            };
            checked += 1;
            if actual == asset.sha256.trim().to_lowercase() {
                continue;
            }
            let corrupt = assets_dir.join(format!("{name}.corrupt"));
            // Windows rename 不覆盖已存在目标：先清旧隔离件（瞬时句柄
            // 占用让 rename 失败 = 本轮跳过该文件，下轮启动再试——不升级
            // 为致命，见返回值语义）。
            let _ = nemesis_utils::fsutil::remove_file_resilient(&corrupt);
            match std::fs::rename(&path, &corrupt) {
                Ok(()) => {
                    tracing::warn!(
                        "[board_asset] cached asset `{name}` sha256 drifted \
                         (registered {}, actual {actual}) — quarantined as `{name}.corrupt`",
                        asset.sha256.trim().to_lowercase()
                    );
                    quarantined += 1;
                }
                Err(e) => {
                    tracing::warn!(
                        "[board_asset] cached asset `{name}` sha256 drifted but \
                         quarantine failed ({e}) — will retry on next startup"
                    );
                }
            }
        }
        Ok((checked, quarantined))
    }

    /// 崩溃孤儿 `.part` 按龄清扫（横扫四轮，2026-11-06）。fetch 写 `.part`
    /// 的两处窗口：下载中（进程崩溃/被杀即残）与 finalize 失败（本轮起
    /// 失败即清，见 finalize_download）。崩溃窗口的残留此前无人认领——
    /// verify_cached_assets 显式跳过 `.part`，全仓无删除路径，长跑实例
    /// 单调增长。只动 mtime 早于 `max_age` 的文件（生产闸 = `PART_STALE_TTL`
    /// 24h；进行中的下载持续写盘刷新 mtime，不受影响）；`.corrupt` 是
    /// 刻意留证的隔离件，不在射程。消费点：gateway bind 后的后台体检
    /// （services.rs，与 verify_cached_assets 同一 spawn_blocking，清完
    /// 再核验）。返回清除数。
    pub fn sweep_stale_parts(&self, max_age: Duration) -> usize {
        let assets_dir = self.assets_dir();
        let Ok(entries) = std::fs::read_dir(&assets_dir) else {
            return 0;
        };
        let now = std::time::SystemTime::now();
        let mut removed = 0usize;
        // 显式排序（CLAUDE.md diff 自检：read_dir 顺序是平台实现细节）。
        let mut entries: Vec<std::fs::DirEntry> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if !entry.file_name().to_string_lossy().ends_with(".part") {
                continue;
            }
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            // 无 mtime / 未来时间戳（时钟偏斜）= 保守视为新鲜，跳过。
            let fresh = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age < max_age)
                .unwrap_or(true);
            if fresh {
                continue;
            }
            tracing::info!(
                part = %path.display(),
                "[board_asset] sweeping stale .part (crash orphan, never finalized)"
            );
            if nemesis_utils::fsutil::remove_file_resilient(&path) {
                removed += 1;
            }
        }
        removed
    }
}

/// 解析后的工具参数（execute 内部；独立成纯函数便于单测）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AssetArgs {
    /// 拉取：四字段逐字来自 dispatch prompt / 评论里的引用束 JSON。
    /// node_id 可选（新 bundle 带——HTTP 不可达时走集群 RPC 兜底；
    /// 旧 bundle 没有 → 仅 HTTP 语义）。
    Fetch {
        node_url: String,
        asset_ref: String,
        asset_token: String,
        expires_at: i64,
        sha256: String,
        node_id: Option<String>,
    },
    /// 发布：workspace 内文件 → 资产（ref 缺省取文件名）。
    Publish {
        path: String,
        ref_name: Option<String>,
    },
}

/// args JSON → 结构化参数（缺字段 / action 词表外 / 空值一律诚实报错
/// ——args_validator 兜的是 schema 层，语义层这里自己守）。
pub(crate) fn parse_asset_args(args: &str) -> Result<AssetArgs, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("invalid JSON args: {e}"))?;
    match v.get("action").and_then(|x| x.as_str()).unwrap_or("") {
        "fetch" => {
            let node_url = str_field(&v, "node_url")?;
            let asset_ref = str_field(&v, "asset_ref")?;
            let asset_token = str_field(&v, "asset_token")?;
            let expires_at = v
                .get("expires_at")
                .and_then(|x| x.as_i64())
                .ok_or("missing or non-integer expires_at")?;
            let sha256 = str_field(&v, "sha256")?;
            // 可选：bundle 的 node_id 字段（RPC 兜底寻址）。空串视同缺省。
            let node_id = v
                .get("node_id")
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Ok(AssetArgs::Fetch {
                node_url,
                asset_ref,
                asset_token,
                expires_at,
                sha256,
                node_id,
            })
        }
        "publish" => {
            let path = str_field(&v, "path")?;
            let ref_name = v
                .get("ref_name")
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Ok(AssetArgs::Publish { path, ref_name })
        }
        other => Err(format!(
            "action must be \"fetch\" or \"publish\", got {other:?}"
        )),
    }
}

fn str_field(v: &serde_json::Value, key: &str) -> Result<String, String> {
    let s = v
        .get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if s.is_empty() {
        return Err(format!("missing or empty {key}"));
    }
    Ok(s)
}

/// fetch 参数前置校验（不碰网络）：ref 过白名单、sha256 是 64 hex（大小写
/// 不敏感，归一为小写）、拼出最终下载 URL。返回 (url, 归一 sha256)。
pub(crate) fn validate_fetch_params(
    node_url: &str,
    asset_ref: &str,
    asset_token: &str,
    expires_at: i64,
    sha256: &str,
) -> Result<(String, String), String> {
    nemesis_board::sanitize_asset_ref(asset_ref)?;
    let sha = sha256.trim().to_lowercase();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "sha256 must be 64 hex chars, got {} chars",
            sha256.trim().len()
        ));
    }
    let base = node_url.trim_end_matches('/');
    let url = format!(
        "{base}/api/board/asset/{asset_ref}?asset_token={asset_token}&expires_at={expires_at}"
    );
    Ok((url, sha))
}

/// fetch 用的 SSRF 配置：放行内网/回环（集群互拉的本态），metadata 照拦。
#[cfg(feature = "security")]
fn fetch_ssrf_guard() -> nemesis_security::ssrf::Guard {
    nemesis_security::ssrf::Guard::new(nemesis_security::ssrf::SsrfConfig {
        block_private_ips: false,
        block_localhost: false,
        block_metadata: true,
        ..nemesis_security::ssrf::SsrfConfig::default()
    })
    .expect("ssrf config with no custom cidrs always parses")
}

/// publish 文件大小守卫（纯函数便于单测）。
pub(crate) fn validate_publish_size(size: u64) -> Result<(), String> {
    if size > MAX_PUBLISH_BYTES {
        return Err(format!(
            "file too large for board asset: {size} bytes (max {MAX_PUBLISH_BYTES})"
        ));
    }
    Ok(())
}

/// 读本节点集群 node_id（gateway bind 后与 node url 同拍落盘；读不到 =
/// 空串 = bundle 不带该字段，消费方仅 HTTP 通路——非集群/旧网关形态的
/// 诚实退化，不是错误）。本体已下沉 `nemesis_board::asset_token`
/// （B1.5 回灌漏斗收编：写回交付线程与资产工具双侧公共薄读，单一真相源）。
pub(crate) use nemesis_board::asset_token::read_asset_node_id;

/// download_file 错误分类（纯函数便于单测）：nemesis-http-pool 的
/// download_file 中 reqwest send 阶段失败（DNS 解析 / 连接拒绝 / 连接
/// 超时——连接级，换通路才有意义）统一前缀 `download request: `；HTTP
/// 状态错是 `HTTP xxx`（403/404 = 通路在、凭据/实体有问题）；读体/写盘
/// 是本地 IO（`read body`/`write`/`mkdir`）。**只有连接级才触发 RPC
/// 兜底**——业务错兜底是噪音（token 过期换个通路一样过期）。
fn is_connection_level_error(e: &str) -> bool {
    e.starts_with("download request: ")
}

impl BoardAssetTool {
    /// fetch：SSRF 闸（如启用）→ HTTP 直连下载 → 连接级失败时集群 RPC
    /// 分块兜底 → sha256 校验 → 原子改名落定。任何失败都清掉 part 文件，
    /// 不留半截内容。
    /// 取资产（HTTP 直连 → 连接级失败走集群 RPC 分块兜底）。
    /// crate 内第二消费点：board_review_assets（验收链取图，非工具路径
    /// ——评审代码程序化调用，与 agent 工具共用同一取回/校验实现）。
    pub(crate) async fn do_fetch(
        &self,
        node_url: &str,
        asset_ref: &str,
        asset_token: &str,
        expires_at: i64,
        sha256: &str,
        node_id: Option<&str>,
        max_bytes: u64,
    ) -> Result<String, String> {
        let (url, expected_sha) =
            validate_fetch_params(node_url, asset_ref, asset_token, expires_at, sha256)?;

        // SSRF 闸（R829：validate→fetch 双解析 rebinding TOCTOU 关闭）：
        // 旧形态 `validate_url` 只在闸内解析一次，落 downloads 走共享池
        // 再解析一次——两跳之间 DNS 可换面（闸放行公网 IP、连接落
        // metadata/link-local）。与 loop_tools/connector 同款纪律：collect
        // 返回验证过的 IP 集直接钉死 client，连接不再走 DNS。本面 guard
        // 宽松（block_private/localhost=false，集群互拉本态），可绕类=
        // metadata/link-local/reserved/CIDR——正是钉死要关的窗。
        // Ok(空集)=白名单直通（无 IP 可钉）；security 关=无闸，strict 纪律
        // （不跟随重定向）由下方调用承担。
        #[cfg(feature = "security")]
        let pinned_client = match fetch_ssrf_guard().resolve_and_validate_collect(&url) {
            Err(e) => return Err(format!("url blocked by ssrf guard: {e}")),
            Ok(ips) if !ips.is_empty() => {
                nemesis_agent::image_attach::build_pinned_no_redirect_client(
                    &url,
                    &ips,
                    "nemesisbot-board-asset",
                    std::time::Duration::from_secs(10),
                    std::time::Duration::from_secs(30),
                )
            }
            Ok(_) => None,
        };
        #[cfg(not(feature = "security"))]
        let pinned_client: Option<reqwest::Client> = None;

        let dest = self.assets_dir().join(format!("{asset_ref}.part"));
        let pool = nemesis_http_pool::pool::shared_pool();
        // HTTP 腿有界下载（Content-Length 预检 + 流式硬上限，帽由调用方传：
        // agent 路径 = MAX_FETCH_BYTES / 评审取图 = MAX_IMAGE_BYTES）——
        // 曾 resp.bytes() 无界缓冲，恶意/失控远端可把任意大响应灌进内存。
        // RPC 兜底腿自带 MAX_RPC_FETCH_BYTES 闸，两腿都有界。
        // 走 strict（不跟随重定向）——reqwest 默认策略自动跟随 ≤10 跳
        // 会把恶意 peer 的 `302 → metadata/内网端点` 变成第二跳请求，
        // 整条绕闸（同类）。资产 URL 是 peer 直连地址，重定向无合法用途；
        // 对端不可达走下方连接级错误 → RPC 兜底，语义不受影响。
        let download = if let Some(client) = &pinned_client {
            pool.download_file_capped_on(client, &url, &dest.to_string_lossy(), max_bytes)
                .await
        } else {
            pool.download_file_capped_strict(&url, &dest.to_string_lossy(), max_bytes)
                .await
        };
        match download {
            Ok(()) => {
                let (final_path, size) = self
                    .finalize_download(&dest, asset_ref, &expected_sha)
                    .await?;
                Ok(format!(
                    "Asset `{asset_ref}` downloaded and sha256-verified ({size} bytes) → {}",
                    final_path.display()
                ))
            }
            Err(e) => {
                if !is_connection_level_error(&e) {
                    // HTTP 业务错 / 本地 IO 错：通路没问题，换通路无意义。
                    let _ = nemesis_utils::fsutil::remove_file_resilient_async(&dest).await;
                    return Err(format!("download failed: {e}"));
                }
                // 连接级失败 → 集群 RPC 兜底（需要集群句柄 + bundle 带来
                // 的提供方 node_id，两者缺一诚实报缺）。
                let Some(cluster) = self.cluster.as_ref() else {
                    let _ = nemesis_utils::fsutil::remove_file_resilient_async(&dest).await;
                    return Err(format!(
                        "download failed: {e} — provider unreachable over HTTP, \
                         and this node has no cluster connection for RPC fallback"
                    ));
                };
                let Some(node_id) = node_id.filter(|s| !s.is_empty()) else {
                    let _ = nemesis_utils::fsutil::remove_file_resilient_async(&dest).await;
                    return Err(format!(
                        "download failed: {e} — provider unreachable over HTTP, \
                         and the reference bundle carries no node_id (legacy \
                         bundle), so cluster RPC fallback is unavailable"
                    ));
                };
                match self
                    .fetch_via_rpc(
                        cluster,
                        node_id,
                        asset_ref,
                        asset_token,
                        expires_at,
                        &expected_sha,
                        &dest,
                    )
                    .await
                {
                    Ok((final_path, size)) => Ok(format!(
                        "Asset `{asset_ref}` fetched via cluster RPC from `{node_id}` \
                         and sha256-verified ({size} bytes) → {}",
                        final_path.display()
                    )),
                    Err(rpc_err) => {
                        let _ = nemesis_utils::fsutil::remove_file_resilient_async(&dest).await;
                        Err(format!(
                            "download failed: {e}; cluster RPC fallback via \
                             `{node_id}` also failed: {rpc_err}"
                        ))
                    }
                }
            }
        }
    }

    /// 落定共享腿（HTTP 与 RPC 两路共用）：sha256 校验 → 原子改名。
    /// **任何失败**（校验读失败 / sha 漂移 / 改名失败）都清掉 part 文件
    /// 再上抛——「任何失败都清掉 part 文件」不变量在共享腿单点兑现
    /// （此前 rename 失败与校验读失败经 `?` 直上抛漏清，半截内容留在
    /// 盘面；横扫四轮修复）。清理尽力而为：瞬时句柄占用下的残留交
    /// sweep_stale_parts 按龄兜底。
    async fn finalize_download(
        &self,
        dest: &Path,
        asset_ref: &str,
        expected_sha: &str,
    ) -> Result<(PathBuf, u64), String> {
        let result = self.finalize_step(dest, asset_ref, expected_sha);
        if result.is_err() {
            // BUG-20261207-001：_async 变体，睡眠退避不堵 worker。
            let _ = nemesis_utils::fsutil::remove_file_resilient_async(dest).await;
        }
        result
    }

    /// finalize_download 的校验改名主体（失败统一由外壳清 part）。
    fn finalize_step(
        &self,
        dest: &Path,
        asset_ref: &str,
        expected_sha: &str,
    ) -> Result<(PathBuf, u64), String> {
        let actual_sha = nemesis_board::sha256_file(dest)?;
        if actual_sha != expected_sha {
            return Err(format!(
                "sha256 mismatch: expected {expected_sha}, got {actual_sha} — \
                 file discarded; request a fresh reference if the source changed"
            ));
        }
        let final_path = self.assets_dir().join(asset_ref);
        std::fs::rename(dest, &final_path)
            .map_err(|e| format!("finalize {}: {e}", final_path.display()))?;
        let size = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
        Ok((final_path, size))
    }

    /// RPC 兜底腿：asset.meta（对表登记 sha256 与 bundle 比对 + 64MiB
    /// 上限预检）→ asset.chunk 256KB 循环拉取 → 拼包 sha256 校验 → 写
    /// part（finalize_download 做校验改名）。数据全内存拼装——64MiB
    /// 上限即内存上界（HTTP 路径 bytes() 同为全内存，量级一致）。
    #[allow(clippy::too_many_arguments)]
    async fn fetch_via_rpc(
        &self,
        cluster: &Arc<Cluster>,
        node_id: &str,
        asset_ref: &str,
        asset_token: &str,
        expires_at: i64,
        expected_sha: &str,
        dest: &Path,
    ) -> Result<(PathBuf, u64), String> {
        let creds = serde_json::json!({
            "asset_ref": asset_ref,
            "asset_token": asset_token,
            "expires_at": expires_at,
        });

        // 1) meta：提供方文件漂移检测（登记 sha ≠ bundle sha = 源已变，
        //    照搬会拿到坏实体——直接拒绝，提示要新引用）。
        let raw = cluster
            .call_with_context_async(
                node_id,
                crate::board::asset_rpc::ACTION_ASSET_META,
                creds.clone(),
                ASSET_META_TIMEOUT,
            )
            .await?;
        let meta: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("asset.meta response malformed: {e}"))?;
        let provider_sha = meta
            .get("sha256")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if provider_sha != expected_sha {
            return Err(format!(
                "provider content sha256 ({provider_sha}) does not match the \
                 reference bundle ({expected_sha}) — file changed since the \
                 bundle was issued; request a fresh reference"
            ));
        }
        let size = meta
            .get("size")
            .and_then(|v| v.as_u64())
            .ok_or("asset.meta response missing size")?;
        if size > MAX_RPC_FETCH_BYTES {
            return Err(format!(
                "asset too large for RPC fallback: {size} bytes \
                 (max {MAX_RPC_FETCH_BYTES}) — fetch over HTTP from the same \
                 network segment instead"
            ));
        }

        // 2) 分块拉取（256KB 步进；服务端另有 1MiB 钳制兜底）。
        let mut buf: Vec<u8> = Vec::with_capacity(size as usize);
        let mut offset: u64 = 0;
        while offset < size {
            let len = RPC_CHUNK_BYTES.min(size - offset);
            let raw = cluster
                .call_with_context_async(
                    node_id,
                    crate::board::asset_rpc::ACTION_ASSET_CHUNK,
                    serde_json::json!({
                        "asset_ref": asset_ref,
                        "asset_token": asset_token,
                        "expires_at": expires_at,
                        "offset": offset,
                        "len": len,
                    }),
                    ASSET_CHUNK_TIMEOUT,
                )
                .await?;
            let chunk: serde_json::Value = serde_json::from_slice(&raw)
                .map_err(|e| format!("asset.chunk response malformed: {e}"))?;
            let data_b64 = chunk
                .get("data")
                .and_then(|v| v.as_str())
                .ok_or("asset.chunk response missing data")?;
            let data = nemesis_cluster::transfer::b64_decode(data_b64)?;
            buf.extend_from_slice(&data);
            offset += len;
        }
        if buf.len() as u64 != size {
            return Err(format!(
                "RPC transfer incomplete: expected {size} bytes, got {}",
                buf.len()
            ));
        }

        // 3) 端到端完整性 + 落定（写 part → finalize 校验改名）。
        let actual = nemesis_board::sha256_bytes(&buf);
        if actual != expected_sha {
            return Err(format!(
                "sha256 mismatch after RPC transfer: expected {expected_sha}, \
                 got {actual}"
            ));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
        }
        std::fs::write(dest, &buf).map_err(|e| format!("write {}: {e}", dest.display()))?;
        self.finalize_download(dest, asset_ref, expected_sha).await
    }

    /// publish：workspace 边界自查（本工具是把文件分发给其他节点的出口，
    /// 自己守边界，不依赖外层分类）→ 拷贝进 assets → 登记索引 → 签发
    /// 引用束。origin_issue 留空（发布时未必知道归属；dispatch 侧登记
    /// 才带 issue 绑定）。
    async fn do_publish(
        &self,
        path: &str,
        ref_name: Option<&str>,
        session_key: &str,
    ) -> Result<String, String> {
        let source = self.resolve_publish_source(path, session_key)?;
        let meta =
            std::fs::metadata(&source).map_err(|e| format!("source {}: {e}", source.display()))?;
        if !meta.is_file() {
            return Err(format!("source {} is not a regular file", source.display()));
        }
        validate_publish_size(meta.len())?;

        let ref_name = match ref_name {
            Some(r) => r.to_string(),
            None => source
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
        };
        nemesis_board::sanitize_asset_ref(&ref_name)?;

        let assets_dir = self.assets_dir();
        std::fs::create_dir_all(&assets_dir)
            .map_err(|e| format!("mkdir {}: {e}", assets_dir.display()))?;
        let dest = assets_dir.join(&ref_name);
        std::fs::copy(&source, &dest).map_err(|e| format!("copy to {}: {e}", dest.display()))?;
        let sha = nemesis_board::sha256_file(&dest)?;
        let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);

        let db_path = self.workspace.join("board").join("board.db");
        let store = nemesis_board::BoardStore::open(&db_path, "NB")?;
        store.register_asset(nemesis_board::NewAsset {
            ref_name: ref_name.clone(),
            origin_issue: None,
            sha256: sha.clone(),
            size: size as i64,
        })?;

        let secret = nemesis_board::load_or_create_secret(
            &nemesis_path::resolve_asset_secret_path_in_workspace(&self.workspace),
        )?;
        let url_path = nemesis_path::resolve_asset_node_url_path_in_workspace(&self.workspace);
        let node_url = std::fs::read_to_string(&url_path)
            .map_err(|e| {
                format!(
                    "node url file {} unreadable ({e}) — the local gateway must be \
                     running once with board+cluster before assets can be served",
                    url_path.display()
                )
            })?
            .trim()
            .to_string();
        if node_url.is_empty() {
            return Err(format!("node url file {} is empty", url_path.display()));
        }

        let bundle = nemesis_board::issue_asset_bundle(
            &secret,
            &ref_name,
            &sha,
            size as i64,
            &node_url,
            &read_asset_node_id(&self.workspace),
            nemesis_board::DEFAULT_TOKEN_TTL_SECS,
        );
        let bundle_json =
            serde_json::to_string(&bundle).map_err(|e| format!("serialize bundle: {e}"))?;
        Ok(format!(
            "Asset `{ref_name}` published ({size} bytes, sha256 {sha}).\n\
             Reference bundle (valid {}s):\n{bundle_json}\n\
             Paste this bundle into the board thread (board_discuss) or the \
             delivery comment so the requester can download it.",
            nemesis_board::DEFAULT_TOKEN_TTL_SECS
        ))
    }

    /// publish 源路径解析：绝对路径 canonicalize 后必须在 workspace 内
    /// （8.3 短名/大小写安全比较，见 nemesis-path::canonicalize_for_compare）。
    /// 相对路径**绑定会话优先锚会话 home**（generate_image 的产物位——
    /// 2026-11-12 会话资产区改造后产物落
    /// `<homes_root>/agents/<类型树>/<id>/home/images`，worker 发布自己
    /// 刚生成的图像用相对路径即可命中），home 内无此文件回落 workspace
    /// 根（存量行为不变——旧产物 / 模板文件照常可发布）。两臂都过
    /// workspace 边界闸（会话 home 本就在 workspace 内，canonicalize
    /// 比较对 `..`/符号链接越界同闸）。
    fn resolve_publish_source(&self, raw: &str, session_key: &str) -> Result<PathBuf, String> {
        let p = Path::new(raw);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.homes_root
                .as_ref()
                .filter(|_| !session_key.is_empty())
                .and_then(|root| {
                    nemesis_agent::session_home::resolve_session_home(root, session_key)
                })
                .map(|home| home.join(p))
                .filter(|in_home| in_home.exists())
                .unwrap_or_else(|| self.workspace.join(p))
        };
        let ws = nemesis_path::paths::canonicalize_for_compare(&self.workspace);
        let resolved = nemesis_path::paths::canonicalize_for_compare(&candidate);
        if !resolved.starts_with(&ws) {
            return Err(format!(
                "path {} is outside the workspace — board_asset.publish only \
                 accepts files inside the workspace",
                candidate.display()
            ));
        }
        Ok(candidate)
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for BoardAssetTool {
    fn description(&self) -> String {
        "Fetch a task asset from the providing node (HTTP download with \
         HMAC token + sha256 verification; if the provider is unreachable \
         over HTTP, automatically falls back to cluster RPC chunked \
         transfer when the bundle carries a node_id), or publish a local \
         workspace file as a board asset that other nodes can download. \
         For fetch, pass the fields of the reference bundle verbatim. For \
         publish, the result includes a reference bundle to paste into the \
         board thread so the requester can download your file."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["fetch", "publish"],
                    "description": "fetch = download a referenced asset; publish = share a local file."
                },
                "node_url": {
                    "type": "string",
                    "description": "fetch: provider base url from the bundle (node_url field)."
                },
                "asset_ref": {
                    "type": "string",
                    "description": "fetch: asset reference name from the bundle (asset_ref field)."
                },
                "asset_token": {
                    "type": "string",
                    "description": "fetch: HMAC token from the bundle (asset_token field)."
                },
                "expires_at": {
                    "type": "integer",
                    "description": "fetch: expiry unix seconds from the bundle (expires_at field)."
                },
                "sha256": {
                    "type": "string",
                    "description": "fetch: expected sha256 (64 hex chars) to verify the download."
                },
                "node_id": {
                    "type": "string",
                    "description": "fetch: optional provider cluster node id from the bundle (node_id field). Enables cluster RPC fallback when direct HTTP is unreachable; omit for legacy bundles."
                },
                "path": {
                    "type": "string",
                    "description": "publish: file path (relative or absolute). Relative paths resolve against your session's asset home first (where generate_image saves), then the workspace root."
                },
                "ref_name": {
                    "type": "string",
                    "description": "publish: optional asset reference name (defaults to the file name)."
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        match parse_asset_args(args)? {
            AssetArgs::Fetch {
                node_url,
                asset_ref,
                asset_token,
                expires_at,
                sha256,
                node_id,
            } => {
                self.do_fetch(
                    &node_url,
                    &asset_ref,
                    &asset_token,
                    expires_at,
                    &sha256,
                    node_id.as_deref(),
                    // agent 工具路径帽 = MAX_FETCH_BYTES（= publish 帽）：
                    // 登记表合法资产全体 ≤ publish 帽，超帽「资产」只能是
                    // 恶意/失控远端——诚实报错好过无界内存（见常量文档）；
                    // 评审取图路径（board_review_assets）另传 MAX_IMAGE_BYTES。
                    MAX_FETCH_BYTES,
                )
                .await
            }
            AssetArgs::Publish { path, ref_name } => {
                self.do_publish(&path, ref_name.as_deref(), &context.session_key)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests;
