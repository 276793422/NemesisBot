//! Shared HTTP connection pool with retry support, connection reuse, and shared client.

use std::sync::Arc;
use std::time::Duration;

/// Connection pool configuration.
#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// BUG-20261114-038 命名对齐实现：reqwest 没有 per-host **活跃**连接
    /// 上限旋钮（上游 reqwest#776 仍 open）——本值经 `pool_max_idle_per_host`
    /// 只约束**保活复用的空闲连接**；并发请求超出空闲池时 hyper 照常按需
    /// 开新连接，不受本值限制。旧名 `max_connections_per_host` 承诺的节流
    /// 语义从未存在，防消费方把它当并发闸读。
    pub max_idle_connections_per_host: usize,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    /// 大文件下载面（插件工具链档案等）的独立总预算。主 client 的
    /// request_timeout（30s）服务交互式请求——大档案在非 CDN 快车道网络
    /// 上必超（实录 2026-12-11：jadx 71MB 经共享池 30s 恒被掐断，
    /// started→finished=30.4s 锁死证据；600s 档在同文件慢窗口仍不足——
    /// 本机→GitHub 节流波动 ~50-250KB/s，71MB 最坏 ~24min）。下载面单独
    /// 放宽到 1h 封顶，交互面预算不变。
    pub download_timeout: Duration,
    /// 分段下载单段读停滞闸：流式读期间连续无字节到达的最大容忍时长。
    /// 节流窗口 ~44KB/s 的流每几百 ms 必有 chunk，超时无字节 = 连接假死
    /// （实录 2026-12-12：GitHub CDN 单连接静默挂死 40min——bytes_stream
    /// 无超时则 stream.next() 永等，一轮拖满 1h deadline）。触发后该段按
    /// 失败处理走既有重试/折半路径（新连接重新拉段）。
    pub segment_stall_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_retries: u32,
    pub retry_delay: Duration,
    pub user_agent: String,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_idle_connections_per_host: 10,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            download_timeout: Duration::from_secs(3600),
            segment_stall_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(90),
            max_retries: 3,
            retry_delay: Duration::from_millis(500),
            user_agent: "NemesisBot/1.0".to_string(),
        }
    }
}

/// Shared HTTP connection pool wrapper around reqwest.
pub struct ConnectionPool {
    config: PoolConfig,
    client: reqwest::Client,
    /// 不跟随重定向的伴生 client。reqwest 默认策略自动
    /// 跟随 ≤10 跳——「先过 SSRF 闸再发请求」的调用面闸只覆盖显式 URL，
    /// 对端 302 指向内网/元数据端点即整条绕闸（web_fetch 修过的同类
    /// 形态）。守卫类下载面走 [`Self::download_file_capped_strict`]；
    /// 普通面维持 [`Self::client`] 语义不变。
    ///
    /// BUG-20261114-037：`None` = 构建失败（fail-closed）——默认 client
    /// 的重定向策略是**跟随**，静默回退等于 SSRF 重定向纪律失效；strict
    /// 下载面诚实报错，绝不静默降级。
    no_redirect_client: Option<reqwest::Client>,
    /// 大文件下载面伴生 client：同主 client 语义（跟随重定向），唯一差异
    /// = timeout 用 [`PoolConfig::download_timeout`]（默认 1h）+ h1.1
    /// （单发大文件不受惠于 h2 多路复用）。构建失败回落主 client（30s
    /// 预算维持现行为）+ loud warn——下载面无安全语义分叉，降级只是预算
    /// 回到旧行为，可观测即可。
    download_client: reqwest::Client,
}

impl ConnectionPool {
    /// Create a new connection pool.
    pub fn new(config: PoolConfig) -> Self {
        // 主 client 无安全语义：构建失败回退默认 client 语义维持（超时/
        // 池配置丢失），但 loud warn 可观测——此前 unwrap_or_default 静默。
        let client = match reqwest::Client::builder()
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            .pool_max_idle_per_host(config.max_idle_connections_per_host)
            .pool_idle_timeout(config.idle_timeout)
            .user_agent(&config.user_agent)
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(
                    target: "nemesis_http_pool",
                    error = %e,
                    "default client build failed; falling back to reqwest::Client::default() (timeout/pool config lost)"
                );
                reqwest::Client::default()
            }
        };
        // BUG-20261114-037：strict client 构建失败不再静默回退——
        // unwrap_or_default 的默认 client 跟随重定向，等于 SSRF 重定向
        // 纪律 fail-open。改 fail-closed：None + strict 面诚实报错。
        let no_redirect_client = match reqwest::Client::builder()
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            .pool_max_idle_per_host(config.max_idle_connections_per_host)
            .pool_idle_timeout(config.idle_timeout)
            .user_agent(&config.user_agent)
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(
                    target: "nemesis_http_pool",
                    error = %e,
                    "no-redirect client build failed; strict downloads will fail closed (no redirect-following fallback)"
                );
                None
            }
        };

        // 大文件下载面伴生 client（build 在 Self 字面量前——fallback 需在
        // config/client 被 move 前借用它们）。http1_only：单发大文件下载不
        // 受惠于 h2 多路复用，且 objects.githubusercontent.com 部分路由的
        // h2 长流有断流失速嫌疑（jadx 71MB 两次大预算耗尽而同窗口 15MB
        // h1.1 畅通——curl h1.1 可拖完同文件，h2 无对比手段，按嫌疑消除
        // 原则钉 h1.1，无安全语义分叉）。
        let download_client = match reqwest::Client::builder()
            .connect_timeout(config.connect_timeout)
            .timeout(config.download_timeout)
            .pool_max_idle_per_host(config.max_idle_connections_per_host)
            .pool_idle_timeout(config.idle_timeout)
            .user_agent(&config.user_agent)
            .http1_only()
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(
                    target: "nemesis_http_pool",
                    error = %e,
                    "download client build failed; falling back to main client (30s request budget — large downloads will cap early)"
                );
                client.clone()
            }
        };

        Self {
            config,
            client,
            no_redirect_client,
            download_client,
        }
    }

    /// Create with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(PoolConfig::default())
    }

    /// Get a reference to the underlying reqwest client.
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Execute a GET request.
    pub async fn get(&self, url: &str) -> Result<reqwest::Response, reqwest::Error> {
        self.client.get(url).send().await
    }

    /// Execute a GET request with retry.
    pub async fn get_with_retry(&self, url: &str) -> Result<reqwest::Response, reqwest::Error> {
        retry_request(
            self.config.max_retries,
            self.config.retry_delay,
            || self.client.get(url).send(),
            retryable_get,
        )
        .await
    }

    /// Execute a POST request with JSON body.
    pub async fn post_json(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, reqwest::Error> {
        self.client.post(url).json(body).send().await
    }

    /// Execute a POST request with JSON body and retry.
    pub async fn post_json_with_retry(
        &self,
        url: &str,
        body: serde_json::Value,
    ) -> Result<reqwest::Response, reqwest::Error> {
        retry_request(
            self.config.max_retries,
            self.config.retry_delay,
            || {
                let body = body.clone();
                async move { self.client.post(url).json(&body).send().await }
            },
            retryable_connect_only,
        )
        .await
    }

    /// Execute a POST request with raw body.
    pub async fn post(
        &self,
        url: &str,
        content_type: &str,
        body: &[u8],
    ) -> Result<reqwest::Response, reqwest::Error> {
        self.client
            .post(url)
            .header("Content-Type", content_type)
            .body(body.to_vec())
            .send()
            .await
    }

    /// Download a file from a URL, writing to the specified path.
    pub async fn download_file(&self, url: &str, dest_path: &str) -> Result<(), String> {
        self.download_file_capped(url, dest_path, u64::MAX).await
    }

    /// [`Self::download_file`] 的有界版（第 6 轮审计）：
    /// `max_bytes` 上限内才落盘——曾 `resp.bytes()` 无界缓冲，恶意/失控
    /// 远端可把任意大响应灌进内存（磁盘弹药）。两道闸：Content-Length
    /// 预检（超限在传输前拒绝）+ 分块累积硬上限（缺/谎报 Content-Length
    /// 的 chunked 响应由实收字节兜底）。`u64::MAX` = 不限（旧语义）。
    ///
    /// 语义注记：本方法用默认 client，**跟随重定向**。
    /// 调用方若先过了 SSRF 闸（闸只覆盖显式 URL，逐跳不重放），必须改用
    /// [`Self::download_file_capped_strict`]。
    pub async fn download_file_capped(
        &self,
        url: &str,
        dest_path: &str,
        max_bytes: u64,
    ) -> Result<(), String> {
        self.download_file_capped_on(&self.client, url, dest_path, max_bytes)
            .await
    }

    /// [`Self::download_file_capped`] 的不跟随重定向版：
    /// reqwest 默认策略自动跟随 ≤10 跳，而「先过 SSRF 闸再发请求」的调用
    /// 面（board 资产拉取等）闸只查显式 URL——对端 302 指向
    /// metadata/内网端点即整条绕闸。本方法遇 3xx 直接按 `HTTP <status>`
    /// 报错，跳转裁决权交还调用方（与 web_fetch 手动逐跳过闸同一纪律；
    /// 构成不安全跳转时由上层错误路径自然处理，无 second request 落地）。
    ///
    /// BUG-20261114-037 fail-closed：strict client 构建失败（如 rustls
    /// CryptoProvider 歧义、UA 含非法头字符）时**诚实报错**——绝不回退到
    /// 跟随重定向的默认 client（那等于重定向纪律静默失效）。
    pub async fn download_file_capped_strict(
        &self,
        url: &str,
        dest_path: &str,
        max_bytes: u64,
    ) -> Result<(), String> {
        let Some(client) = self.no_redirect_client.as_ref() else {
            return Err(
                "no-redirect client unavailable: strict client build failed \
                 (refusing to fall back to redirect-following default)"
                    .to_string(),
            );
        };
        self.download_file_capped_on(client, url, dest_path, max_bytes)
            .await
    }

    /// 大文件下载面：语义与 [`Self::download_file_capped`] 全同（跟随
    /// 重定向 + 双闸），唯一差异 = 走 [`Self::download_client`]（独立长
    /// 预算 `PoolConfig::download_timeout`，默认 1h（3600s；旧注释误写
    /// 600s，BUG-20261217-023）——插件工具链档案
    /// 等 71MB 级发行物在共享池 30s 交互预算下必被掐断（2026-12-11 实录）。
    /// 交互面预算不变。
    pub async fn download_file_capped_lenient(
        &self,
        url: &str,
        dest_path: &str,
        max_bytes: u64,
    ) -> Result<(), String> {
        self.download_file_capped_on(&self.download_client, url, dest_path, max_bytes)
            .await
    }

    /// 下载实现的统一定义：`max_bytes` 双闸（Content-Length 预检 +
    /// 流式硬上限）+ 全量缓冲后落盘。**落盘是裸 `std::fs::write` 非原子**
    /// ——原子性由调用方负责（board 资产面走 `.part` 临时名 + finalize
    /// 改名；修正：旧注释宣称「原子落盘」与实现不符）。重定向行为
    /// 由传入的 client 决定（两个公开入口的唯一差异点）。
    ///
    /// `pub`（R829）：board 资产拉取面自建 DNS 钉死 client（SSRF 防
    /// rebinding TOCTOU——闸解析过的 IP 直接 resolve，连接不再走 DNS），
    /// 经本方法复用有界下载，语义与 [`Self::download_file_capped_strict`]
    /// 全同、仅 client 来源不同。
    pub async fn download_file_capped_on(
        &self,
        client: &reqwest::Client,
        url: &str,
        dest_path: &str,
        max_bytes: u64,
    ) -> Result<(), String> {
        let resp = client.get(url).send().await.map_err(|e| {
            format!(
                "download request: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            )
        })?;

        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }

        Self::write_response_capped(resp, dest_path, max_bytes).await
    }

    /// 把已收到的成功 HTTP 响应按上限流式落盘（单一真相源：
    /// [`Self::download_file_capped_on`] 与 [`Self::download_file_capped_parallel`]
    /// 的 200 直通臂共用——无 Range 语义的一次性端点/预签名 URL 无需二次 GET）。
    async fn write_response_capped(
        resp: reqwest::Response,
        dest_path: &str,
        max_bytes: u64,
    ) -> Result<(), String> {
        if let Some(len) = resp.content_length()
            && len > max_bytes
        {
            return Err(format!(
                "download too large: Content-Length {len} > cap {max_bytes}"
            ));
        }

        let mut body: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();
        use futures::StreamExt;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                format!(
                    "read body: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                )
            })?;
            if body.len() as u64 + chunk.len() as u64 > max_bytes {
                return Err(format!(
                    "download too large: exceeded cap {max_bytes} while streaming"
                ));
            }
            body.extend_from_slice(&chunk);
        }

        if let Some(parent) = std::path::Path::new(dest_path).parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir: {}", e))?;
        }

        std::fs::write(dest_path, &body).map_err(|e| format!("write: {}", e))?;

        Ok(())
    }

    /// 并行分片下载面（节流 CDN 的结构性对策，2026-12-11 toolchain 实录
    /// 驱动）：单连接拉 71MB 级档案在本机→GitHub 路径上反复死于长连接
    /// 失速/边缘掐断（30s/600s/693s 三次三形态），而多路并发连接各自
    /// 独立拿满每路吞吐——按 Range 分片并发即绕开长连接脆弱性。
    ///
    /// 流程：Range 探测（`bytes=0-0` 看 206/Content-Range）→ 服务器返回
    /// 200（无视 Range）= **直接消费本次响应**（不浪费第二次 GET，兼容
    /// 一次性端点/预签名 URL）；416 或 206 缺 Content-Range = 回落单连接
    /// [`Self::download_file_capped_lenient`]（语义零损失）；正常 206 =
    /// N 路并发分段（N = ceil(total/segment_bytes)，帽 8）按偏移写盘，
    /// 失败段自适应折半重试 → 总量核对；失败时清理预分配的半成品。
    ///
    /// 总帽 `max_bytes` 语义不变（探测期 Content-Range 总长预检）；走
    /// [`Self::download_client`]（h1.1 + download_timeout 长预算——分段
    /// 短命，预算只是兜底封顶）。
    pub async fn download_file_capped_parallel(
        &self,
        url: &str,
        dest_path: &str,
        max_bytes: u64,
        segment_bytes: u64,
    ) -> Result<(), String> {
        // Range 探测：1 字节取样。
        let probe = self
            .download_client
            .get(url)
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send()
            .await
            .map_err(|e| {
                format!(
                    "range probe: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                )
            })?;
        // 416 = 典型 0 字节资源拒 bytes=0-0 → 丢弃探测响应、回落单连接。
        if probe.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            drop(probe);
            return self
                .download_file_capped_lenient(url, dest_path, max_bytes)
                .await;
        }
        if !probe.status().is_success() {
            return Err(format!("HTTP {}", probe.status()));
        }
        // 200 = 服务器无视 Range 并已在 probe 中返回完整正文 → 直接流式落盘
        // （不再二次 GET：省一次往返，且一次性 HTTP 服务/单次签名 URL 不炸）。
        if probe.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Self::write_response_capped(probe, dest_path, max_bytes).await;
        }
        let Some(total) = probe
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next()?.parse::<u64>().ok())
        else {
            // 206 但 Content-Range 缺席/形态不符 → probe 正文只有 1 字节，
            // 丢弃后回落无 Range 单连接。
            drop(probe);
            return self
                .download_file_capped_lenient(url, dest_path, max_bytes)
                .await;
        };
        drop(probe);
        if total > max_bytes {
            return Err(format!(
                "download too large: total {total} > cap {max_bytes}"
            ));
        }
        if let Some(parent) = std::path::Path::new(dest_path).parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir: {}", e))?;
        }
        if total == 0 {
            std::fs::write(dest_path, b"").map_err(|e| format!("write empty: {}", e))?;
            return Ok(());
        }
        // 主句柄截断建文件 + 预分配长度；分段各自**独立打开**句柄按偏移
        // 写（Windows DuplicateHandle 语义下 try_clone 的句柄与原句柄共享
        // 文件指针——并发 seek/write 互踩；独立 OpenOptions 句柄才各有各
        // 的指针，std 打开默认全共享模式允许同文件多写句柄）。
        let main = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(dest_path);
        let prealloc = match main {
            Ok(f) => f.set_len(total).map_err(|e| format!("preallocate: {}", e)),
            Err(e) => Err(format!("open dest: {}", e)),
        };
        if let Err(pre_err) = prealloc {
            // 预分配臂（open/set_len 失败）同样不留半成品（BUG-20270101-012）：
            // set_len 失败（现实触发：大档案 2GiB 帽下磁盘满 ENOSPC）时文件
            // 已被 truncate 建为 0 字节 ghost——与 run_parallel_segments 失败
            // 臂同款清理（NotFound 视为成功；open 失败臂本无文件，同理无害）。
            let _ = Self::cleanup_partial_download(dest_path).await;
            return Err(pre_err);
        }

        let res = self
            .run_parallel_segments(url, dest_path, total, segment_bytes)
            .await;
        if res.is_err() {
            // 失败不留预分配半成品；dest 旧内容已被 truncate+预分配覆盖，
            // 删除的是已损坏文件——与单连接路径「失败不触碰旧文件」语义
            // 不同（旧注释误称「语义对齐」）。BUG-20261217-023
            let _ = Self::cleanup_partial_download(dest_path).await;
        }
        res
    }

    /// 并行下载失败路径的半成品清理（BUG-20261213-034：裸单发 `remove_file`
    /// 在 Windows 瞬时句柄（AV 实时扫描刚写完的预分配大文件）下假失败 →
    /// 残留最大 2GiB 全零文件无限期滞留；fsutil 韧性包装给 ~4.4s 退避窗，
    /// NotFound 视为成功，耗尽 warn 留痕——与 board_asset_tool 失败清理
    /// 同族同强度）。
    async fn cleanup_partial_download(dest_path: &str) -> bool {
        nemesis_utils::fsutil::remove_file_resilient_async(dest_path).await
    }

    async fn run_parallel_segments(
        &self,
        url: &str,
        dest_path: &str,
        total: u64,
        segment_bytes: u64,
    ) -> Result<(), String> {
        // 段数帽 8 时**重算段长**（否则尾段截断——实录：71MB/8MiB=9 段被
        // 帽成 8 段 × 原 8MiB = 只覆盖 64MiB，尾部 7.3MB 从未被请求，总量
        // 核对守卫拦截为 size mismatch）。帽后段长 = ceil(total/n)。
        let seg = segment_bytes.max(1);
        let n_raw = total.div_ceil(seg).max(1);
        let n = n_raw.min(8) as usize;
        let seg_eff = total.div_ceil(n as u64).max(1);
        // BUG-20261213-038：帽 8 重算段长后尾部可能出现空段（start 越界的
        // 反转区间，如 total=20/seg=2 → 第 8 段 (21,19)）——过滤掉，空段
        // 覆盖零字节；不过滤则 want=end-start+1 在 debug 减法溢出 panic、
        // release 包装成非法 Range 全下载失败。
        let mut pending: Vec<(u64, u64)> = (0..n as u64)
            .map(|i| {
                (
                    i * seg_eff,
                    ((i + 1) * seg_eff).saturating_sub(1).min(total - 1),
                )
            })
            .filter(|(s, e)| s <= e)
            .collect();

        // 自适应分片轮（恶劣窗口实录驱动：52min 窗口里 8.3MB 长段活不过
        // CDN 连接耐心）——失败段折半重试（段越短命越抗恶劣窗口），最小
        // 子段 1MiB 以下不再折半（只重试）；并发帽 8（超出滚入下一轮）；
        // 总截止线 = download_timeout（兜底封顶，实测正常窗口 ~15min 内
        // 完成）。轮间退避 3s。
        const MIN_SPLIT: u64 = 1024 * 1024;
        const MAX_CONCURRENCY: usize = 8;
        const MAX_ROUNDS: u32 = 8;
        let deadline = tokio::time::Instant::now() + self.config.download_timeout;
        let mut written = 0u64;
        let mut round = 0u32;
        loop {
            round += 1;
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "parallel download deadline exceeded（round {round}，剩 {pending_len} 段未落）",
                    pending_len = pending.len()
                ));
            }
            let batch: Vec<(u64, u64)> = pending
                .drain(..pending.len().min(MAX_CONCURRENCY))
                .collect();
            let mut futs = Vec::with_capacity(batch.len());
            for (start, end) in &batch {
                let handle = std::fs::OpenOptions::new()
                    .write(true)
                    .open(dest_path)
                    .map_err(|e| format!("open segment handle: {}", e))?;
                futs.push(Self::download_segment(
                    &self.download_client,
                    url,
                    handle,
                    *start,
                    *end,
                    deadline,
                    self.config.segment_stall_timeout,
                ));
            }
            let results = futures::future::join_all(futs).await;
            let mut failures = 0usize;
            let mut last_err = String::new();
            for (r, (start, end)) in results.into_iter().zip(batch) {
                match r {
                    Ok(bytes) => written += bytes,
                    Err(e) => {
                        failures += 1;
                        last_err = e;
                        let len = end - start + 1;
                        if len > MIN_SPLIT {
                            // 折半：两半都重新入队（失败段从此短命）。
                            let mid = start + len / 2;
                            pending.push((start, mid - 1));
                            pending.push((mid, end));
                        } else {
                            pending.push((start, end));
                        }
                    }
                }
            }
            if pending.is_empty() {
                break;
            }
            if round >= MAX_ROUNDS {
                return Err(format!(
                    "parallel download failed after {round} rounds（{failures} 失败段，剩 {} 段未落；末次段失败: {last_err}）",
                    pending.len()
                ));
            }
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
        if written != total {
            return Err(format!(
                "size mismatch after parallel download: wrote {written} / total {total}"
            ));
        }
        Ok(())
    }

    /// 单段下载（[`Self::download_file_capped_parallel`] 内部件）：Range
    /// 拉 `start..=end` 流式写句柄偏移处；失败自动重试一次（节流路径的
    /// 瞬时 RST 常态化——一次重试吃掉绝大多数瞬时失败）。返回实写字节数。
    async fn download_segment(
        client: &reqwest::Client,
        url: &str,
        mut file: std::fs::File,
        start: u64,
        end: u64,
        deadline: tokio::time::Instant,
        stall: Duration,
    ) -> Result<u64, String> {
        let want = end - start + 1;
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            // 截止线段级入口检查（实录 2026-12-12：全局 deadline 只在轮
            // 边界检查时，单轮内段请求各带 1h 超时——恶劣窗口里一轮就能
            // 独走数小时，deadline 形同虚设。入口查 = 过线后不再发新请求；
            // 在飞请求由自身超时自然收敛）。
            if tokio::time::Instant::now() >= deadline {
                return Err("download deadline exceeded（段入口检查）".to_string());
            }
            let resp = client
                .get(url)
                .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
                .send()
                .await
                .map_err(|e| {
                    format!(
                        "request: {}",
                        nemesis_utils::http_redact::reqwest_error_for_log(&e)
                    )
                })?;
            if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                use std::io::Seek;
                file.seek(std::io::SeekFrom::Start(start))
                    .map_err(|e| format!("seek: {}", e))?;
                let mut written = 0u64;
                let mut stream = resp.bytes_stream();
                use futures::StreamExt;
                let mut failed: Option<String> = None;
                loop {
                    // 读停滞闸：流式读期间连续无字节到达 = 连接假死（CDN
                    // 恶劣窗口实录——无此闸则 stream.next() 永等拖满全局
                    // deadline）。触发走段失败路径，重试换新连接。
                    let next = match tokio::time::timeout(stall, stream.next()).await {
                        Ok(n) => n,
                        Err(_) => {
                            failed = Some(format!(
                                "segment stalled（>{}s 无字节到达，连接假死）",
                                stall.as_secs()
                            ));
                            break;
                        }
                    };
                    let Some(chunk) = next else {
                        break;
                    };
                    match chunk {
                        Ok(c) => {
                            // BUG-20261219-004：实收超发（越过本段 want）不许落盘，
                            // 对齐单连接路径实收兜底闸——超发会覆写邻居段已写
                            // 区域且段「成功」后终量核对不设防，静默损坏档案。
                            if written + c.len() as u64 > want {
                                failed = Some(format!(
                                    "segment over-delivery（请求 {want} 字节，实收超限拦截）"
                                ));
                                break;
                            }
                            use std::io::Write;
                            file.write_all(&c).map_err(|e| format!("write: {}", e))?;
                            written += c.len() as u64;
                        }
                        Err(e) => {
                            failed = Some(nemesis_utils::http_redact::reqwest_error_for_log(&e));
                            break;
                        }
                    }
                }
                match failed {
                    None if written == want => return Ok(written),
                    None => failed = Some(format!("short read {written}/{want}")),
                    _ => {}
                }
                if attempt >= 2 {
                    return Err(failed.unwrap_or_else(|| "segment failed".to_string()));
                }
                // 重试：回 seek 起点重写（下一次 loop 重新 seek）。
            } else if attempt >= 2 {
                return Err(format!("HTTP {}（分片请求）", resp.status()));
            } else {
                // 非 206（如瞬时 429/5xx）：短暂退避后重试一次。
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
    }

    /// Get the pool configuration.
    pub fn config(&self) -> &PoolConfig {
        &self.config
    }
}

/// Global shared pool singleton (uses OnceLock for safe static access).
static GLOBAL_POOL: std::sync::OnceLock<Arc<ConnectionPool>> = std::sync::OnceLock::new();

/// Get or create the global shared connection pool.
pub fn shared_pool() -> Arc<ConnectionPool> {
    GLOBAL_POOL
        .get_or_init(|| Arc::new(ConnectionPool::with_defaults()))
        .clone()
}

/// GET（幂等）的可重试判定：连接级失败 + 请求超时。
fn retryable_get(e: &reqwest::Error) -> bool {
    e.is_connect() || e.is_timeout()
}

/// POST（非幂等）的可重试判定：只认连接级失败——请求尚未发出，天然幂等。
/// 请求超时可能在服务端已接收并处理后触发，重试 = 双提交（webhook/通知
/// 类端点双投递）。
fn retryable_connect_only(e: &reqwest::Error) -> bool {
    e.is_connect()
}

/// Execute a request with retry logic (total attempts = 1 + `max_retries`;
/// backoff = `retry_delay` × 2^attempt).
///
/// 此前 `max_retries`/`retry_delay` 硬编码（3 / 500ms
/// 基数），[`PoolConfig`] 的两个配置项声名从未消费（配置 max_retries=0
/// 关重试完全无效）。现由调用方传入实际消费；重试面按请求幂等性分派
/// （[`retryable_get`] / [`retryable_connect_only`]）。
async fn retry_request<F, Fut, P>(
    max_retries: u32,
    retry_delay: Duration,
    mut f: F,
    retryable: P,
) -> Result<reqwest::Response, reqwest::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
    P: Fn(&reqwest::Error) -> bool,
{
    let mut last_err = None;

    for attempt in 0..=max_retries {
        match f().await {
            Ok(resp) => return Ok(resp),
            Err(e) => {
                if retryable(&e) {
                    last_err = Some(e);
                    if attempt < max_retries {
                        tokio::time::sleep(retry_delay * 2u32.pow(attempt)).await;
                    }
                } else {
                    return Err(e);
                }
            }
        }
    }

    Err(last_err.unwrap())
}

#[cfg(test)]
mod tests;
