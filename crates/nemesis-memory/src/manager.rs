//! Unified memory manager that combines all stores.
//!
//! `MemoryManager` is the main entry point for the memory subsystem. It owns
//! a general `MemoryStore` (entries), an `EpisodicStore` (conversation
//! episodes), a `GraphStore` (knowledge graph), and an optional `VectorStore`
//! (semantic search). It exposes high-level operations mirroring the Go
//! `Manager`: `store`, `query`, `get`, `delete`, `close`, `init_vector_store`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::RwLock;

use crate::episodic::{Episode, EpisodicStore, FileEpisodicStore};
use crate::graph::{GraphEntity, GraphQueryResult, GraphStore, GraphTriple, InMemoryGraphStore};
use crate::local_store::TfIdfLocalStore;
use crate::store::{LocalStore, MemoryStore};
use crate::types::{Entry, MemoryType, ScoredEntry, SearchResult, VectorConfig};
use crate::vector::embedding_config;
use crate::vector::{StoreConfig, VectorStore};

/// Minimum cosine similarity for AUTO-INJECT retrieval (loop.rs
/// `prefetch_memory_context`). Deliberately LOWER than the store config's
/// 0.7 (tuned for the agent's deliberate `memory_search`): auto-inject must
/// catch loosely-related memories, not just high-confidence matches.
/// Single source of truth — store query and loop-side filtering both gate
/// on this value via `search_auto_inject`.
pub const AUTO_INJECT_MIN_SCORE: f64 = 0.35;

// -- 召回记账 metadata 键（Entry.metadata 内的保留键）-------------------
// 值形态：recall_count = 十进制计数；last_recall / last_recall_turn = 字符串。

/// 累计召回次数（十进制字符串）。
pub const META_RECALL_COUNT: &str = "recall_count";
/// 最近一次召回时间（RFC3339）。
pub const META_LAST_RECALL: &str = "last_recall";
/// 最近一次召回的幂等标记（`session_key \u{1} turn_marker`）。
pub const META_RECALL_TURN: &str = "last_recall_turn";

/// forget 谱系传导报告（`forget_with_cascade` 返回值）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ForgetCascade {
    /// 源条目（keyword store / 向量镜像）是否发生了删除。
    pub source_deleted: bool,
    /// 连带归档的派生条目 `(id, 正文摘要)`——归档非删除，可查证。
    pub archived_derived: Vec<(String, String)>,
}

/// 正文摘要（preview/报告用，按字符截断——不用字节，避免切开 UTF-8）。
fn truncate_content(s: &str) -> String {
    if s.chars().count() <= 80 {
        s.to_string()
    } else {
        let cut: String = s.chars().take(80).collect();
        format!("{cut}…")
    }
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Configuration for the memory manager.
#[derive(Debug, Clone)]
pub struct Config {
    /// Root directory for file-based stores (episodic, etc.).
    pub data_dir: PathBuf,
    /// Optional vector search configuration.
    pub vector: VectorConfig,
}

impl Config {
    /// Create config pointing at the given data directory.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            vector: VectorConfig::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// MemoryManager
// ---------------------------------------------------------------------------

/// Unified memory manager combining all storage backends.
///
/// Wraps a general-purpose `MemoryStore`, an `EpisodicStore`, a `GraphStore`,
/// and an optional `VectorStore`. The `enabled` flag controls whether most
/// operations are allowed; when disabled, reads return empty results and
/// writes are silently ignored -- matching the Go `Manager` semantics.
pub struct MemoryManager {
    /// General-purpose memory store (entries with TF-IDF / keyword search).
    store: Arc<dyn MemoryStore>,
    /// Episodic conversation store.
    episodic: Arc<dyn EpisodicStore>,
    /// Knowledge graph store.
    graph: Arc<dyn GraphStore>,
    /// Optional vector store for semantic search.
    vector_store: RwLock<Option<Arc<VectorStore>>>,
    /// Whether vector search is active (may differ from vector_store being Some).
    /// When false, search/store skip the vector store even if it is initialized.
    /// This allows disabling at runtime without dropping the ONNX plugin.
    vector_enabled: RwLock<bool>,
    /// Whether the memory system is active.
    enabled: RwLock<bool>,
    /// Root data directory (used for vector store paths).
    data_dir: PathBuf,
    /// 召回质量闸（项2 P2；gateway 装配期注入，缺席 = 过滤直通）。
    recall_gate: RwLock<Option<Arc<crate::recall_gate::RecallGate>>>,
    /// 内容闸（#47 记忆投毒隔离；gateway 装配期注入，缺席 = 写入直通）。
    content_gate: RwLock<Option<Arc<dyn crate::quarantine::MemoryContentGate>>>,
}

impl MemoryManager {
    /// Build a `MemoryManager` with default in-memory / file-backed stores.
    ///
    /// The general store is an in-memory `LocalStore` with word-overlap scoring.
    /// Use `new_with_jsonl` for a JSONL-persisted + TF-IDF-backed store.
    ///
    /// The graph store is persisted to `{data_dir}/graph/` when the directory
    /// exists or can be created.
    pub fn new(config: &Config) -> Self {
        let episodic_dir = config.data_dir.join("episodic");
        let graph_dir = config.data_dir.join("graph");
        let graph = InMemoryGraphStore::new().with_persistence(graph_dir);
        Self {
            store: Arc::new(LocalStore::new()),
            episodic: Arc::new(FileEpisodicStore::new(episodic_dir)),
            graph: Arc::new(graph),
            vector_store: RwLock::new(None),
            vector_enabled: RwLock::new(false),
            enabled: RwLock::new(true),
            data_dir: config.data_dir.clone(),
            recall_gate: RwLock::new(None),
            content_gate: RwLock::new(None),
        }
    }

    /// Build a `MemoryManager` backed by a JSONL-persisted TF-IDF store.
    ///
    /// The store file is `{data_dir}/memory/store.jsonl`. This mirrors the Go
    /// constructor which always creates a `localStore`.
    ///
    /// The graph store is persisted to `{data_dir}/graph/`.
    pub async fn new_with_jsonl(config: &Config) -> Result<Self, String> {
        let episodic_dir = config.data_dir.join("episodic");
        let store_path = config.data_dir.join("memory").join("store.jsonl");
        let graph_dir = config.data_dir.join("graph");

        let tfidf_store = TfIdfLocalStore::new(&store_path).await?;
        let graph = InMemoryGraphStore::new().with_persistence(graph_dir);

        Ok(Self {
            store: Arc::new(tfidf_store),
            episodic: Arc::new(FileEpisodicStore::new(episodic_dir)),
            graph: Arc::new(graph),
            vector_store: RwLock::new(None),
            vector_enabled: RwLock::new(false),
            enabled: RwLock::new(true),
            data_dir: config.data_dir.clone(),
            recall_gate: RwLock::new(None),
            content_gate: RwLock::new(None),
        })
    }

    /// Create a `MemoryManager` with config-based enhanced memory auto-detection.
    ///
    /// Reads `config.enhanced_memory.json` from `config_dir` for the unified
    /// configuration (enabled flag + model definitions), then tries to
    /// auto-detect and load the ONNX plugin.
    ///
    /// Flow:
    /// - No config file → basic memory (no vector store)
    /// - Config `enabled: false` → basic memory (previously failed or manually disabled)
    /// - Config `enabled: true` + plugin DLL found → vector store with semantic search
    /// - Config `enabled: true` + plugin missing/fails → writes `enabled: false` to disk, basic memory
    ///
    /// Never panics or returns an error.
    ///
    /// v3 批次 4（③）：这是**主域形态**——init 失败两臂会把
    /// `enabled:false` 写回 `config_dir`（共享 workspace/config），让下次
    /// 启动跳过重试。域 manager（会话私有池/项目域/worker 域）共享同一
    /// config_dir，任一域 init 失败都会把全局增强记忆开关翻转——域构造
    /// 必须走 [`Self::with_config_dir_for_domain`]。
    pub fn with_config_dir(data_dir: &Path, config_dir: &Path) -> Self {
        Self::build_with_config_dir(data_dir, config_dir, true)
    }

    /// 域形态构造（v3 批次 4 ③）：与 [`Self::with_config_dir`] 同一装配
    /// 流程，但 init 失败两臂（插件缺席 / 向量库初始化失败）**只降级本
    /// 实例**（vector_enabled=false，基础记忆照常），**绝不写回共享
    /// config.enhanced_memory.json**——该域会话记忆功能诚实不可用，全局
    /// 开关与主域不受牵连（分离制的 fail-closed 边界：禁回落主池是调用
    /// 方语义，本构造只保证不写全局配置）。
    pub fn with_config_dir_for_domain(data_dir: &Path, config_dir: &Path) -> Self {
        Self::build_with_config_dir(data_dir, config_dir, false)
    }

    fn build_with_config_dir(data_dir: &Path, config_dir: &Path, persist_disable: bool) -> Self {
        let mut cfg = Config::new(data_dir);
        cfg.vector.config_dir = Some(config_dir.to_string_lossy().to_string());

        // 1. Load unified embedding config (contains enabled + models)
        let emb_config = embedding_config::load_embedding_config(config_dir);

        // 2. Create MemoryManager (basic memory always available)
        let mgr = Self::new(&cfg);

        // 3. Attempt vector store init only when config says enabled
        if !emb_config.enabled {
            tracing::info!(
                "[Memory] Enhanced memory disabled (config.enhanced_memory.json: enabled = false)"
            );
            return mgr;
        }

        // Auto-detect plugin (platform-specific filename in {exe_dir}/plugins/)
        let plugin_path = match Self::detect_plugin_path() {
            Some(p) => p,
            None => {
                let filename = nemesis_utils::plugin_library_filename("plugin_onnx");
                tracing::warn!(
                    "[Memory] Plugin not found at {{exe_dir}}/plugins/{}. \
                     Disabling enhanced memory.",
                    filename
                );
                if persist_disable {
                    Self::disable_enhanced_memory_config(config_dir, &emb_config);
                }
                return mgr;
            }
        };

        cfg.vector.plugin_path = Some(plugin_path.clone());

        let storage_path = data_dir.join("vector").join("vector_store.jsonl");
        // BUG-20261209-015：此前 max_results/similarity_threshold 硬编码
        // 10/0.7——config.enhanced_memory.json 的持久化值（config.set 写入
        // 臂）无任何消费点。现从 emb_config 消费（serde default 与旧硬
        // 编码一致，存量配置零迁移）。
        let store_config = StoreConfig {
            embedding_tier: "plugin".into(),
            plugin_path: Some(plugin_path),
            config_dir: cfg.vector.config_dir.clone(),
            max_results: emb_config.max_results,
            similarity_threshold: emb_config.similarity_threshold,
            storage_path: storage_path.to_string_lossy().to_string(),
        };

        match mgr.init_vector_store(Some(store_config)) {
            Ok(()) => {
                *mgr.vector_enabled.write() = true;
                tracing::info!("[Memory] Vector store initialized");
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "[Memory] Vector store init failed, disabling enhanced memory"
                );
                if persist_disable {
                    Self::disable_enhanced_memory_config(config_dir, &emb_config);
                }
            }
        }

        mgr
    }

    /// Write `enabled: false` to config.enhanced_memory.json so the next
    /// restart skips the vector store init attempt entirely.
    /// Preserves the rest of the config (models, active tier).
    fn disable_enhanced_memory_config(
        config_dir: &Path,
        emb_config: &embedding_config::EmbeddingConfig,
    ) {
        let mut disabled = emb_config.clone();
        disabled.enabled = false;
        embedding_config::save_embedding_config(&disabled, config_dir);
    }

    /// Auto-detect plugin library path next to the current executable.
    ///
    /// Checks `{exe_dir}/plugins/` for the platform-appropriate library name.
    pub fn detect_plugin_path() -> Option<String> {
        nemesis_utils::find_plugin_library("plugin_onnx").map(|p| p.to_string_lossy().to_string())
    }

    /// Enable or disable vector search at runtime without dropping the store.
    ///
    /// When disabled, `search()` and `store_entry_to_vector()` skip the vector
    /// store entirely. The ONNX plugin stays alive in memory for instant re-enable.
    pub fn set_vector_enabled(&self, enabled: bool) {
        *self.vector_enabled.write() = enabled;
        tracing::info!(
            "[Memory] Vector search {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }

    /// Report whether the vector store is live (in-memory index active).
    ///
    /// The web Dashboard store command uses this to choose between the live
    /// `store_entry` path (embed + immediately searchable by the agent's
    /// memory_search / auto-inject, persisted by the adapter) and a raw JSONL
    /// append at the load path (ingested with embeddings only when the store
    /// is (re-)initialized).
    pub fn is_vector_enabled(&self) -> bool {
        *self.vector_enabled.read()
    }

    /// BUG-20261114-032：vector 操作的守卫纪律执行点（单一真相源）。
    /// 把 `Option<Arc<VectorStore>>` clone 出读守卫并立即丢守卫——后续
    /// embed 推理（tens-of-ms ONNX，reply 通道同步阻塞）与持久化 IO 一律
    /// 不在 manager 读守卫内跑。守卫只护 Option 槽位（init/close 换装）；
    /// 槽位外的操作由 Arc 保活 + VectorStore 自身内部锁（docs RwLock）
    /// 保护，语义与 `embed_text` 的句柄外提先例一致。
    fn vector_store_cloned(&self) -> Option<Arc<VectorStore>> {
        self.vector_store.read().clone()
    }

    /// 测试探针：vector_store 锁当前是否无任何持有者（读/写皆无）。
    /// 回归锁用——embed 闭包内断言本探针为 true，锁死「守卫不跨推理」。
    #[cfg(test)]
    pub fn vector_store_lock_free_for_write(&self) -> bool {
        self.vector_store.try_write().is_some()
    }

    /// Initialize the vector store at runtime (e.g. from a Dashboard toggle).
    ///
    /// If the vector store is already initialized, just enables it.
    /// Otherwise creates a new one from the current config.
    /// Returns `Err` if the plugin DLL or model files are missing.
    pub fn init_vector_store_from_config(&self, config_dir: &Path) -> Result<(), String> {
        // Already initialized → just enable
        if self.vector_store.read().is_some() {
            *self.vector_enabled.write() = true;
            tracing::info!("[Memory] Vector store already initialized, enabled");
            return Ok(());
        }

        // Detect plugin
        let filename = nemesis_utils::plugin_library_filename("plugin_onnx");
        let plugin_path =
            Self::detect_plugin_path().ok_or_else(|| format!("{} not found", filename))?;

        let storage_path = self.data_dir.join("vector").join("vector_store.jsonl");
        // BUG-20261209-015：与 build_with_config_dir 同源——运行时开关
        // （Dashboard 子记忆启用）建的向量库同样消费持久化的召回参数，
        // 不再硬编码 10/0.7。
        let emb_cfg = embedding_config::load_embedding_config(config_dir);
        let store_config = StoreConfig {
            embedding_tier: "plugin".into(),
            plugin_path: Some(plugin_path),
            config_dir: Some(config_dir.to_string_lossy().to_string()),
            max_results: emb_cfg.max_results,
            similarity_threshold: emb_cfg.similarity_threshold,
            storage_path: storage_path.to_string_lossy().to_string(),
        };

        self.init_vector_store(Some(store_config))?;
        *self.vector_enabled.write() = true;
        tracing::info!("[Memory] Vector store created and enabled at runtime");
        Ok(())
    }

    /// Build a `MemoryManager` with custom store implementations (for testing).
    pub fn with_backends(
        store: Arc<dyn MemoryStore>,
        episodic: Arc<dyn EpisodicStore>,
        graph: Arc<dyn GraphStore>,
    ) -> Self {
        Self {
            store,
            episodic,
            graph,
            vector_store: RwLock::new(None),
            vector_enabled: RwLock::new(false),
            enabled: RwLock::new(true),
            data_dir: PathBuf::new(),
            recall_gate: RwLock::new(None),
            content_gate: RwLock::new(None),
        }
    }

    // -- 召回质量闸（项2 P2）------------------------------------------------

    /// 注入召回质量闸（gateway/agent_factory 装配期调用；重复调用 = 替换）。
    pub fn set_recall_gate(&self, gate: Arc<crate::recall_gate::RecallGate>) {
        *self.recall_gate.write() = Some(gate);
    }

    /// 闸统计快照（`memory.status` / Dashboard 消费）；闸缺席 = None。
    pub fn recall_gate_stats(&self) -> Option<crate::recall_gate::RecallGateStats> {
        self.recall_gate.read().as_ref().map(|g| g.stats())
    }

    /// 召回命中过滤（loop 侧 `prefetch_memory_context` 消费点）。闸缺席 =
    /// 原样返回（直通现状，loop 零新分支）；在场 = 一次批量小模型判定后
    /// 过滤（失败 fail-open 全保留，语义见 [`crate::recall_gate`]）。
    pub async fn filter_recall_hits(&self, query: &str, hits: Vec<String>) -> Vec<String> {
        let gate = self.recall_gate.read().clone();
        match gate {
            None => hits,
            Some(g) => g.filter(query, hits).await,
        }
    }

    // -- 内容闸（#47 记忆投毒隔离）------------------------------------------

    /// 注入内容闸（gateway 装配期调用；重复调用 = 替换）。闸缺席 = 写入
    /// 直通（升级零行为突变）。
    pub fn set_content_gate(&self, gate: Arc<dyn crate::quarantine::MemoryContentGate>) {
        *self.content_gate.write() = Some(gate);
    }

    /// 扫描一条待写入文本（内部 helper）：闸缺席 = None（直通）。
    fn scan_content(
        &self,
        content: &str,
        source: &str,
    ) -> Option<crate::quarantine::QuarantineRecord> {
        let gate = self.content_gate.read().clone();
        gate?.scan(content, source)
    }

    /// 扫描面公开形态（memory_tools episodic 臂消费：append_episode 不经
    /// store_common，工具层自己扫描 + 盖章 + 诚实回执）。
    pub fn scan_content_public(
        &self,
        content: &str,
        source: &str,
    ) -> Option<crate::quarantine::QuarantineRecord> {
        self.scan_content(content, source)
    }

    /// 隔离过滤（keyword 臂）：召回结果剔除带 quarantine 章的条目，
    /// total 同步收缩（vector 臂在 store 层过滤——章随 metadata 镜像）。
    fn filter_quarantined(result: &mut SearchResult) {
        let before = result.entries.len();
        result
            .entries
            .retain(|s| !crate::quarantine::is_quarantined(&s.entry.metadata));
        if result.entries.len() != before {
            tracing::debug!(
                dropped = before - result.entries.len(),
                "[Memory] quarantined entries filtered from recall result"
            );
        }
        result.total = result.entries.len();
    }

    // -- Lifecycle ----------------------------------------------------------

    /// Reports whether the memory system is active.
    pub fn is_enabled(&self) -> bool {
        *self.enabled.read()
    }

    /// Initialize the vector store and replace the general store with a
    /// `VectorStoreAdapter` so that all entries go through the vector backend.
    ///
    /// After this call `query_semantic` will delegate to the vector store for
    /// embedding-based similarity search.
    ///
    /// If a JSONL persistence file exists at the configured path, previously
    /// saved entries are loaded into memory so they are available for search.
    pub fn init_vector_store(&self, config: Option<StoreConfig>) -> Result<(), String> {
        let store_cfg = config.unwrap_or_else(|| {
            let default_path = self
                .data_dir
                .join("memory")
                .join("vector")
                .join("vector_store.jsonl");
            StoreConfig {
                storage_path: default_path.to_string_lossy().to_string(),
                ..Default::default()
            }
        });

        let vs = Arc::new(VectorStore::new(store_cfg)?);

        // Load previously persisted entries
        if let Err(e) = vs.load_persisted_sync() {
            tracing::warn!(error = %e, "[Memory] Failed to load persisted vector entries");
        }

        *self.vector_store.write() = Some(vs);
        Ok(())
    }

    /// Initialize the vector store with a pre-built embedding function.
    ///
    /// This is a test-only method that allows sharing a single ONNX plugin
    /// across multiple MemoryManager instances via the shared test fixture.
    #[cfg(any(test, feature = "test-fixture"))]
    pub fn init_vector_store_with_embed(
        &self,
        embed: crate::vector::EmbeddingFunc,
        config: StoreConfig,
    ) -> Result<(), String> {
        let vs = Arc::new(VectorStore::new_from_embed(embed, config));
        *self.vector_store.write() = Some(vs);
        Ok(())
    }

    /// (.4): embed a single text through the active vector store's
    /// embedding backend. None when the vector store is inactive or the
    /// embedding call fails (callers degrade). The backend is whatever
    /// `init_vector_store` wired (ONNX plugin when loaded, n-gram fallback
    /// otherwise) — callers don't choose.
    pub fn embed_text(&self, text: &str) -> Option<Vec<f32>> {
        // fix (full review): clone the embed handle OUT of the read
        // guard before the (tens-of-ms ONNX) call — holding the store lock
        // across inference blocked every store writer (init/reload).
        let embed = {
            let vs = self.vector_store.read();
            vs.as_ref().map(|v| v.embed_handle())
        };
        let embed = embed?;
        embed(text).ok()
    }

    /// Gracefully shut down all stores and disable the manager.
    ///
    /// Mirrors Go `Manager.Close`: sets `enabled = false`, then closes each
    /// backend in order (vector -> episodic -> graph -> general). If multiple
    /// errors occur they are concatenated.
    pub async fn close(&self) -> Result<(), String> {
        // Disable first.
        *self.enabled.write() = false;

        let mut errors: Vec<String> = Vec::new();

        // Close vector store.
        // ONNX plugin drop performs blocking I/O; must not run inside an
        // async context (tokio panics "Cannot drop a runtime where blocking
        // is not allowed"). Move the drop to a blocking thread.
        {
            let vs = self.vector_store.write().take();
            if vs.is_some() {
                tokio::task::spawn_blocking(move || drop(vs))
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }

        // Close episodic store -- no async close in the trait, so just drop.
        // The FileEpisodicStore has no resources to release.

        // Close graph store -- InMemoryGraphStore needs no cleanup.

        // Close general store.
        if let Err(e) = self.store.close().await {
            errors.push(format!("store: {e}"));
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("memory close errors: {}", errors.join("; ")))
        }
    }

    // -- General store operations ------------------------------------------

    /// 写入公共路径：内容闸扫描（命中 = **照常入库但盖 quarantine 章**——
    /// 隔离态：召回面全过滤、留取证现场，拒收丢证据）+ keyword store 主写 +
    /// vector 镜像。返回 `(id, 命中章)`；`None` = 干净直通（或闸未装配）。
    async fn store_common(
        &self,
        mut entry: Entry,
        source: &str,
    ) -> Result<(String, Option<crate::quarantine::QuarantineRecord>), String> {
        if !self.is_enabled() {
            return Ok((String::new(), None));
        }
        let hit = self.scan_content(&entry.content, source);
        if let Some(record) = &hit {
            crate::quarantine::mark_quarantine(&mut entry.metadata, record);
        }
        let id = self.store.store(entry.clone()).await?;

        // Also store in the vector store if initialized (adapter pattern)
        self.store_entry_to_vector(&entry, &id);

        Ok((id, hit))
    }

    /// Store a new memory entry and return its ID.
    ///
    /// Silently succeeds when disabled (mirrors Go behaviour).
    /// When the vector store is initialized, the entry is also stored in the
    /// vector store for semantic search (mirrors Go's vectorStoreAdapter).
    pub async fn store_entry(&self, entry: Entry) -> Result<String, String> {
        self.store_common(entry, "memory-store")
            .await
            .map(|(id, _)| id)
    }

    /// 带命中投影的写入（WSAPI `memory.entries_store` 消费）：入库照常
    /// 完成（隔离态），命中章返回给调用方做诚实回执。
    pub async fn store_entry_checked(
        &self,
        entry: Entry,
    ) -> Result<(String, Option<crate::quarantine::QuarantineRecord>), String> {
        self.store_common(entry, "wsapi").await
    }

    /// Store a memory entry (Go-style `Manager.Store`).
    ///
    /// Fills in ID/timestamps if missing, then delegates to the backing store.
    /// When the vector store is initialized, the entry is also stored in the
    /// vector store for semantic search (mirrors Go's vectorStoreAdapter).
    pub async fn store(&self, entry: Entry) -> Result<String, String> {
        self.store_common(entry, "memory-store")
            .await
            .map(|(id, _)| id)
    }

    /// Helper: store an entry in the vector store if it is initialized.
    /// Also persists to disk so data survives restarts.
    fn store_entry_to_vector(&self, entry: &Entry, id: &str) {
        if !*self.vector_enabled.read() {
            return;
        }
        // BUG-20261114-032 守卫纪律：store_entry 内含 embed 推理、
        // persist_entry_sync 是同步磁盘 IO——都不得在 manager 读守卫内跑
        // （阻塞 init/close 写者；parking_lot 写偏好使排队写者再阻塞新
        // 读者）。Arc 外提后两条调用都发生在守卫外。
        let Some(vs) = self.vector_store_cloned() else {
            return;
        };
        let ve = crate::vector::VectorEntry {
            id: id.to_string(),
            // Display form ("short_term") — the read path
            // (parse_memory_type_from_str) parses Display forms; the
            // former Debug-lowercase ("shortterm") lost the type on
            // roundtrip (, quality-hardening goal).
            entry_type: entry.typ.to_string(),
            content: entry.content.clone(),
            metadata: entry.metadata.clone(),
            tags: entry.tags.clone(),
            score: entry.score.unwrap_or(0.0),
            created_at: entry.created_at.to_rfc3339(),
            updated_at: entry.updated_at.to_rfc3339(),
        };
        // BUG-20261130-070：store+persist 必须经组合方法在同一 docs.write()
        // 临界区完成——两步分离形态与 delete/patch 的持锁全量重写交错时
        // 「重写快照已含 X → append X 落在重写之后」会落同 id 双行，
        // 加载不去重、永久自持（详见 VectorStore::store_entry_persisted 注释）。
        if let Err(e) = vs.store_entry_persisted(&ve) {
            tracing::debug!(
                "[Memory] Failed to store+persist entry in vector store: {}",
                e
            );
        }
    }

    /// Search all general memory entries by free-text query.
    ///
    /// When the vector store is initialized, tries semantic search first
    /// and falls back to keyword search (mirrors Go's vectorStoreAdapter).
    pub async fn search(
        &self,
        query: &str,
        memory_type: Option<MemoryType>,
        limit: usize,
    ) -> Result<SearchResult, String> {
        if !self.is_enabled() {
            return Ok(SearchResult {
                entries: Vec::new(),
                total: 0,
            });
        }

        // Try vector store first for semantic search (adapter pattern)
        if *self.vector_enabled.read() {
            // BUG-20261114-032 守卫纪律（embed_text 同款）：Arc 外提、
            // 丢守卫后再 embed 推理——读守卫不跨 tens-of-ms ONNX 调用。
            let vs = self.vector_store_cloned();
            if let Some(vs) = vs {
                let type_filter: Vec<String> =
                    memory_type.map(|mt| mt.to_string()).into_iter().collect();
                let threshold = vs.similarity_threshold();
                // embed 后端故障不毙掉整次搜索：warn + 视作 vector 未命中，
                // 落到 keyword fallback（与空结果同路径）。
                let result = match (vs.embed_handle())(query) {
                    Ok(embedding) => vs
                        .query_with_embedding(&embedding, query, limit, &type_filter, threshold)
                        .unwrap_or_else(|e| {
                            tracing::warn!(
                                error = %e,
                                "[Memory] vector query failed, falling back to keyword search"
                            );
                            crate::vector::QueryResult {
                                entries: Vec::new(),
                                total: 0,
                                query: query.to_string(),
                            }
                        }),
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "[Memory] vector embed failed, falling back to keyword search"
                        );
                        crate::vector::QueryResult {
                            entries: Vec::new(),
                            total: 0,
                            query: query.to_string(),
                        }
                    }
                };
                if !result.entries.is_empty() {
                    let entries: Vec<ScoredEntry> = result
                        .entries
                        .into_iter()
                        .map(|ve| {
                            let entry = Entry {
                                id: ve.id,
                                typ: parse_memory_type_from_str(&ve.entry_type),
                                content: ve.content,
                                metadata: ve.metadata,
                                tags: ve.tags,
                                score: Some(ve.score),
                                created_at: chrono::DateTime::parse_from_rfc3339(&ve.created_at)
                                    .map(|dt| dt.with_timezone(&chrono::Local))
                                    .unwrap_or_else(|_| chrono::Local::now()),
                                updated_at: chrono::DateTime::parse_from_rfc3339(&ve.updated_at)
                                    .map(|dt| dt.with_timezone(&chrono::Local))
                                    .unwrap_or_else(|_| chrono::Local::now()),
                            };
                            ScoredEntry {
                                entry,
                                score: ve.score,
                            }
                        })
                        .collect();

                    let total = entries.len();
                    return Ok(SearchResult { entries, total });
                }
            }
        }

        // Fallback to keyword search（隔离条目对召回面不可见）
        let mut result = self.store.query(query, memory_type, limit).await?;
        Self::filter_quarantined(&mut result);
        Ok(result)
    }

    /// Auto-inject retrieval (`prefetch_memory_context` in nemesis-agent):
    /// semantic search with the LOW recall bar ([`AUTO_INJECT_MIN_SCORE`])
    /// instead of the store config's 0.7 (which is tuned for the agent's
    /// deliberate `memory_search`). Keyword fallback yields score 0.0 →
    /// callers' own bar filters it out, so degrade = no injection.
    ///
    /// 根因修复：store 层 0.7 预过滤曾把 0.35-0.7 之间的相关记忆
    /// 静默裁掉，prefetch 外层的 0.35 阈值形同虚设——注入恒为空。
    pub async fn search_auto_inject(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<SearchResult, String> {
        if !self.is_enabled() {
            return Ok(SearchResult {
                entries: Vec::new(),
                total: 0,
            });
        }
        if *self.vector_enabled.read() {
            // BUG-20261114-032 守卫纪律：Arc 外提、丢守卫后再 embed。
            let vs = self.vector_store_cloned();
            if let Some(vs) = vs {
                // embed 后端故障与 vector inactive 同路径：空结果
                // （auto-inject 是 vector-only 语义——keyword-only 匹配
                // 不触发注入，故障时静默跳过本轮注入而非误用 keyword）。
                let result = match (vs.embed_handle())(query) {
                    Ok(embedding) => vs
                        .query_with_embedding(&embedding, query, limit, &[], AUTO_INJECT_MIN_SCORE)
                        .unwrap_or_else(|e| {
                            tracing::warn!(
                                error = %e,
                                "[Memory] vector query failed; auto-inject suppressed this turn"
                            );
                            crate::vector::QueryResult {
                                entries: Vec::new(),
                                total: 0,
                                query: query.to_string(),
                            }
                        }),
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "[Memory] vector embed failed; auto-inject suppressed this turn"
                        );
                        crate::vector::QueryResult {
                            entries: Vec::new(),
                            total: 0,
                            query: query.to_string(),
                        }
                    }
                };
                let entries: Vec<ScoredEntry> = result
                    .entries
                    .into_iter()
                    .map(|ve| ScoredEntry {
                        entry: Entry {
                            id: ve.id,
                            typ: parse_memory_type_from_str(&ve.entry_type),
                            content: ve.content,
                            metadata: ve.metadata,
                            tags: ve.tags,
                            score: Some(ve.score),
                            created_at: chrono::DateTime::parse_from_rfc3339(&ve.created_at)
                                .map(|dt| dt.with_timezone(&chrono::Local))
                                .unwrap_or_else(|_| chrono::Local::now()),
                            updated_at: chrono::DateTime::parse_from_rfc3339(&ve.updated_at)
                                .map(|dt| dt.with_timezone(&chrono::Local))
                                .unwrap_or_else(|_| chrono::Local::now()),
                        },
                        score: ve.score,
                    })
                    .collect();
                let total = entries.len();
                return Ok(SearchResult { entries, total });
            }
        }
        // Vector store inactive → keyword fallback scores 0.0; return empty
        // (auto-inject must not fire on keyword-only matches).
        Ok(SearchResult {
            entries: Vec::new(),
            total: 0,
        })
    }

    /// Query memories matching the text query with optional type filter.
    ///
    /// Mirrors Go `Manager.Query`. When the vector store is initialized,
    /// tries semantic search first and falls back to keyword search.
    pub async fn query(
        &self,
        query: &str,
        memory_type: Option<MemoryType>,
        limit: usize,
    ) -> Result<SearchResult, String> {
        // Delegate to search which handles the vector store adapter pattern
        self.search(query, memory_type, limit).await
    }

    /// Semantic search using vector embeddings if available, otherwise
    /// falls back to keyword-frequency scoring.
    ///
    /// When the vector store is initialised, the query text is embedded and
    /// compared against stored vectors using cosine similarity. Without a
    /// vector store the general keyword store is used instead.
    pub async fn query_semantic(&self, query: &str, limit: usize) -> Result<SearchResult, String> {
        if !self.is_enabled() {
            return Ok(SearchResult {
                entries: Vec::new(),
                total: 0,
            });
        }

        let limit = if limit == 0 { 5 } else { limit };

        // Try the vector store first. Scope the vector branch to this block —
        // the keyword-store fallback await below must not run inside it
        // (clippy's flow analysis recognizes block scoping, not a bare drop()).
        // BUG-20261114-032 守卫纪律：本块内已无任何守卫（Arc 外提，embed
        // 推理在 manager 读守卫之外跑）。
        let vector_result = {
            let vs = self.vector_store_cloned();
            match vs {
                Some(vs) => {
                    let threshold = vs.similarity_threshold();
                    match (vs.embed_handle())(query) {
                        Ok(embedding) => {
                            match vs.query_with_embedding(&embedding, query, limit, &[], threshold)
                            {
                                Ok(result) => {
                                    // Convert VectorEntry results to SearchResult.
                                    let entries: Vec<ScoredEntry> = result
                                        .entries
                                        .into_iter()
                                        .map(|ve| {
                                            let entry = Entry {
                                                id: ve.id,
                                                typ: parse_memory_type_from_str(&ve.entry_type),
                                                content: ve.content,
                                                metadata: ve.metadata,
                                                tags: ve.tags,
                                                score: Some(ve.score),
                                                created_at: chrono::DateTime::parse_from_rfc3339(
                                                    &ve.created_at,
                                                )
                                                .map(|dt| dt.with_timezone(&chrono::Local))
                                                .unwrap_or_else(|_| chrono::Local::now()),
                                                updated_at: chrono::DateTime::parse_from_rfc3339(
                                                    &ve.updated_at,
                                                )
                                                .map(|dt| dt.with_timezone(&chrono::Local))
                                                .unwrap_or_else(|_| chrono::Local::now()),
                                            };
                                            ScoredEntry {
                                                entry,
                                                score: ve.score,
                                            }
                                        })
                                        .collect();

                                    let total = entries.len();
                                    Some(Ok(SearchResult { entries, total }))
                                }
                                Err(e) => {
                                    // embed 后端故障不毙掉整次查询：warn + 视作 vector
                                    // 不可用（None），落 keyword fallback——与 vs=None
                                    // 同路径。Ok 的空结果仍直接返回（既有语义：vector
                                    // 存在即以 vector 为准）。
                                    tracing::warn!(
                                        error = %e,
                                        "[Memory] vector query failed, falling back to keyword search"
                                    );
                                    None
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "[Memory] vector embed failed, falling back to keyword search"
                            );
                            None
                        }
                    }
                }
                None => None,
            }
        };
        if let Some(res) = vector_result {
            return res;
        }

        // Fallback: keyword search over the general store（隔离条目不可见）。
        let mut result = self.store.query(query, None, limit).await?;
        Self::filter_quarantined(&mut result);
        Ok(result)
    }

    /// Retrieve a memory entry by ID.
    ///
    /// Checks the keyword store first, then falls back to the vector store
    /// if initialized (mirrors Go's vectorStoreAdapter).
    /// 隔离条目对召回面不可见（#47；人工放行走 [`Self::release_quarantined`]
    /// ——那是唯一能看见章的面）。
    pub async fn get(&self, id: &str) -> Result<Option<Entry>, String> {
        if !self.is_enabled() {
            return Ok(None);
        }

        // Try keyword store first
        if let Some(entry) = self.store.get(id).await? {
            if crate::quarantine::is_quarantined(&entry.metadata) {
                return Ok(None);
            }
            return Ok(Some(entry));
        }

        // Fall back to vector store if initialized
        let vs_guard = self.vector_store.read();
        if let Some(ref vs) = *vs_guard
            && let Some(ve) = vs.get_by_id(id)
            && !crate::quarantine::is_quarantined(&ve.metadata)
        {
            return Ok(Some(Entry {
                id: ve.id,
                typ: parse_memory_type_from_str(&ve.entry_type),
                content: ve.content,
                metadata: ve.metadata,
                tags: ve.tags,
                score: Some(ve.score),
                created_at: chrono::DateTime::parse_from_rfc3339(&ve.created_at)
                    .map(|dt| dt.with_timezone(&chrono::Local))
                    .unwrap_or_else(|_| chrono::Local::now()),
                updated_at: chrono::DateTime::parse_from_rfc3339(&ve.updated_at)
                    .map(|dt| dt.with_timezone(&chrono::Local))
                    .unwrap_or_else(|_| chrono::Local::now()),
            }));
        }

        Ok(None)
    }

    /// Delete ("forget") a memory entry by ID.
    ///
    /// BUG-2根修：此前只删 keyword store，向量镜像残留——
    /// keyword 删除后 get/search 落到向量路径仍能召回已「遗忘」的条目。
    /// 对齐 `delete_by_id` 同款双删：keyword 主删 + 同 ID 向量镜像清理
    /// （返回值语义为「任一存储发生了删除」，与 delete_by_id 一致）。
    pub async fn forget(&self, id: &str) -> Result<bool, String> {
        if !self.is_enabled() {
            return Ok(false);
        }
        let mut found = self.store.delete(id).await?;
        // Remove the vector mirror with the same id (id namespace is shared
        // across keyword store and vector mirror — see get()).
        // BUG-20261114-032 同族：delete_entry 命中会重写持久化文件（同步
        // IO），Arc 外提、守卫外跑。
        if let Some(vs) = self.vector_store_cloned()
            && vs.delete_entry(id)
        {
            found = true;
        }
        Ok(found)
    }

    /// Delete a memory entry by ID (alias matching Go `Manager.Delete`).
    pub async fn delete(&self, id: &str) -> Result<bool, String> {
        self.forget(id).await
    }

    // -- （加固）：forget 谱系传导 --

    /// 反查 `id` 的 merge 派生条目（dreaming 谱系消费）：keyword store 扫
    /// `META_DREAM_MERGED_FROM`（逗号分隔源 id 列表）包含目标 id、且尚未
    /// 归档（`META_DREAM_ARCHIVED != "true"`）的条目。forget 前**只读**
    /// 调用（审批 preview 组装），无副作用。
    pub async fn list_derived_of(&self, id: &str) -> Result<Vec<Entry>, String> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }
        // 扫描面必须是合并视图（keyword + 向量权威副本）
        // ——生产 keyword store 是 per-run 内存态，重启后历史 merge-derived
        // 条目只活在向量镜像里；只扫 keyword 会让 forget_with_cascade 的
        // 谱系传导在重启后静默变 no-op（源删了、派生全成无主孤儿）。与
        // run_sweep 的可见性口径（list_all_entries）对齐。
        let all = self.list_all_entries().await?;
        Ok(all
            .into_iter()
            .filter(|e| {
                let merged_from = e
                    .metadata
                    .get(crate::dreaming::META_DREAM_MERGED_FROM)
                    .map(|v| v.split(',').any(|s| s.trim() == id))
                    .unwrap_or(false);
                let not_archived = e
                    .metadata
                    .get(crate::dreaming::META_DREAM_ARCHIVED)
                    .map(|v| v != "true")
                    .unwrap_or(true);
                merged_from && not_archived
            })
            .collect())
    }

    /// forget 源条目 + **级联归档**其 merge 派生条目。归档（archive）非删除
    /// ——对齐 dreaming expire 的 `META_DREAM_ARCHIVED` 盖章哲学（条目可查
    /// 证、可追溯）。graph 三元组层 v1 不级联（诚实边界：谱系只记录在
    /// keyword store 的 merge 产物上，图层无 merge 概念）。
    ///
    /// 返回传导报告：源条目是否删除 + 连带归档的派生条目（id + 正文摘要）。
    pub async fn forget_with_cascade(&self, id: &str) -> Result<ForgetCascade, String> {
        // 先反查（forget 之前——删完就查不到了）。
        let derived = self.list_derived_of(id).await?;
        let source_deleted = self.forget(id).await?;
        let mut archived_derived = Vec::with_capacity(derived.len());
        for mut e in derived {
            let derived_id = e.id.clone();
            let summary = truncate_content(&e.content);
            e.metadata.insert(
                crate::dreaming::META_DREAM_ARCHIVED.to_string(),
                "true".to_string(),
            );
            e.updated_at = chrono::Local::now();
            self.update_entry(e).await?;
            archived_derived.push((derived_id, summary));
        }
        Ok(ForgetCascade {
            source_deleted,
            archived_derived,
        })
    }

    /// List general memory entries with optional type filter and pagination.
    pub async fn list(
        &self,
        memory_type: Option<MemoryType>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Entry>, String> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }
        self.store.list(memory_type, limit, offset).await
    }

    // -- 召回记账 / dreaming 更新通路 ----------------------------------

    /// Upsert 一条记忆（keyword store 整体替换 + vector 镜像字段级 patch）。
    /// dreaming 的宿主产出通路（touch/promote/expire 都不改正文，因此
    /// vector 侧无需重嵌入；merge 走 [`Self::store_entry`] 新建条目）。
    pub async fn update_entry(&self, entry: Entry) -> Result<(), String> {
        if !self.is_enabled() {
            return Ok(());
        }
        self.store.update(entry.clone()).await?;
        self.patch_vector_entry(&entry);
        Ok(())
    }

    /// vector 镜像的字段级 patch（metadata/tags/type/updated_at），不重嵌入。
    /// vector 未启用时静默跳过（keyword store 是本次运行内存内的权威副本）。
    fn patch_vector_entry(&self, entry: &Entry) {
        if !*self.vector_enabled.read() {
            return;
        }
        // BUG-20261114-032 同族：patch 命中会全量重写持久化文件（同步 IO），
        // 同样不在 manager 读守卫内跑。
        let Some(vs) = self.vector_store_cloned() else {
            return;
        };
        let typ = entry.typ.to_string();
        let updated = entry.updated_at.to_rfc3339();
        let hit = vs.patch_entry_fields(
            &entry.id,
            &entry.metadata,
            &entry.tags,
            Some(typ.as_str()),
            Some(updated.as_str()),
        );
        if !hit {
            // keyword store 有、vector 镜像缺（如本运行新建后 vector 暂时
            // 不可用）——诚实 debug，不静默伪装成功。
            tracing::debug!(
                "[Memory] vector patch missed id={} (mirror absent)",
                entry.id
            );
        }
    }

    /// 全量记忆条目（sweep 输入）：keyword store 全量 + vector 持久层
    /// 全量按 id 归并，vector 版本优先（跨运行持久化的权威副本；keyword 的
    /// in-memory LocalStore 只含本运行写入）。
    pub async fn list_all_entries(&self) -> Result<Vec<Entry>, String> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }
        // usize::MAX 一次取尽；keyword store 侧 list 的 limit>0 语义 = 取尽。
        let mut merged: HashMap<String, Entry> = HashMap::new();
        for e in self.store.list(None, usize::MAX, 0).await? {
            merged.insert(e.id.clone(), e);
        }
        if *self.vector_enabled.read() {
            let vs_guard = self.vector_store.read();
            if let Some(ref vs) = *vs_guard {
                for ve in vs.list_entries(&[], 0, usize::MAX).entries {
                    merged.insert(
                        ve.id.clone(),
                        Entry {
                            id: ve.id,
                            typ: parse_memory_type_from_str(&ve.entry_type),
                            content: ve.content,
                            metadata: ve.metadata,
                            tags: ve.tags,
                            score: Some(ve.score),
                            created_at: chrono::DateTime::parse_from_rfc3339(&ve.created_at)
                                .map(|dt| dt.with_timezone(&chrono::Local))
                                .unwrap_or_else(|_| chrono::Local::now()),
                            updated_at: chrono::DateTime::parse_from_rfc3339(&ve.updated_at)
                                .map(|dt| dt.with_timezone(&chrono::Local))
                                .unwrap_or_else(|_| chrono::Local::now()),
                        },
                    );
                }
            }
        }
        Ok(merged.into_values().collect())
    }

    /// 召回记账（①）：对一次检索命中的条目做标记式幂等 touch——
    /// `recall_count` +1、`last_recall` 时间戳刷新。幂等键 =
    /// `session_key \u{1} turn_marker`：条目 metadata 里的 `last_recall_turn`
    /// 与之相同 = 同一轮已计数，诚实跳过（崩溃重启后依然幂等——标记随条目
    /// 持久化）。返回实际 touch 的条目数。
    /// 诚实边界：`last_recall_turn` 是单槽标记（只记「最近一次」）——真实
    /// 接线形态（每次检索独立 token / loop 同轮共享 token）不产生更早轮次的
    /// 交错重放，不做多槽标记集换 metadata 膨胀。
    pub async fn record_recall(
        &self,
        entry_ids: &[String],
        session_key: &str,
        turn_marker: &str,
    ) -> usize {
        if !self.is_enabled() || entry_ids.is_empty() {
            return 0;
        }
        let full_marker = format!("{}\u{1}{}", session_key, turn_marker);
        let now = chrono::Local::now();
        let mut touched = 0usize;
        for id in entry_ids {
            // keyword store 优先、vector 回落——与 get() 同一解析序。
            let Ok(Some(mut entry)) = self.get(id).await else {
                continue;
            };
            if entry
                .metadata
                .get(META_RECALL_TURN)
                .map(|m| m == &full_marker)
                .unwrap_or(false)
            {
                continue;
            }
            let count = entry
                .metadata
                .get(META_RECALL_COUNT)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            entry
                .metadata
                .insert(META_RECALL_COUNT.to_string(), (count + 1).to_string());
            entry
                .metadata
                .insert(META_LAST_RECALL.to_string(), now.to_rfc3339());
            entry
                .metadata
                .insert(META_RECALL_TURN.to_string(), full_marker.clone());
            entry.updated_at = now;
            if self.update_entry(entry).await.is_ok() {
                touched += 1;
            }
        }
        touched
    }

    /// 检索 + 召回记账一步走（①的接线入口）：search 结果逐条 touch。
    /// loop 侧（auto-inject prefetch）拿得到会话上下文时应改用本方法传
    /// `session_key`/`turn_marker`；memory_search 工具层拿不到会话上下文，
    /// 以每轮执行独立 turn token 接线（见 memory_tools::execute_search）。
    pub async fn search_with_recall(
        &self,
        query: &str,
        memory_type: Option<MemoryType>,
        limit: usize,
        session_key: &str,
        turn_marker: &str,
    ) -> Result<SearchResult, String> {
        let result = self.search(query, memory_type, limit).await?;
        let ids: Vec<String> = result.entries.iter().map(|s| s.entry.id.clone()).collect();
        self.record_recall(&ids, session_key, turn_marker).await;
        Ok(result)
    }

    // -- Convenience helpers -----------------------------------------------

    /// Store an episodic memory entry (conversation experience).
    /// Creates an Entry of type Episodic with session metadata.
    ///
    /// Routes through the vector store adapter so data is available for
    /// semantic search when the ONNX plugin is loaded.
    pub async fn store_episodic(
        &self,
        session_key: &str,
        role: &str,
        content: &str,
    ) -> Result<String, String> {
        let entry = Entry::new(MemoryType::Episodic, content.to_string())
            .with_metadata({
                let mut meta = BTreeMap::new();
                meta.insert("session_key".to_string(), session_key.to_string());
                meta.insert("role".to_string(), role.to_string());
                meta
            })
            .with_tags(vec!["conversation".to_string(), role.to_string()]);
        self.store_entry(entry).await
    }

    /// Store a long-term factual memory.
    ///
    /// Routes through the vector store adapter so data is available for
    /// semantic search when the ONNX plugin is loaded.
    pub async fn store_fact(&self, content: &str, tags: Vec<String>) -> Result<String, String> {
        let entry = Entry::new(MemoryType::LongTerm, content.to_string()).with_tags(tags);
        self.store_entry(entry).await
    }

    // -- Episodic operations -----------------------------------------------

    /// Append a conversation episode.
    pub async fn append_episode(&self, episode: Episode) -> Result<String, String> {
        let id = self.episodic.append(episode.clone()).await?;

        // Also store in vector store for semantic search
        let entry = Entry {
            id: id.clone(),
            typ: MemoryType::Episodic,
            content: episode.content.clone(),
            metadata: episode.metadata.clone(),
            tags: episode.tags.clone(),
            score: None,
            created_at: episode.timestamp,
            updated_at: episode.timestamp,
        };
        self.store_entry_to_vector(&entry, &id);

        Ok(id)
    }

    /// Retrieve all episodes for a session.
    pub async fn get_session(&self, session_key: &str) -> Result<Vec<Episode>, String> {
        self.episodic.get_session(session_key).await
    }

    /// Get recent episodes for a session with a limit.
    /// 隔离 episode 不占最近窗口槽位（先过滤再取尾窗——隔离行不挤掉干净行）。
    pub async fn get_recent_episodes(
        &self,
        session_key: &str,
        limit: usize,
    ) -> Result<Vec<Episode>, String> {
        let mut eps = self.episodic.get_session(session_key).await?;
        filter_quarantined_episodes(&mut eps);
        let limit = if limit == 0 { 10 } else { limit };
        if eps.len() > limit {
            eps = eps.split_off(eps.len() - limit);
        }
        Ok(eps)
    }

    /// Search episodic memories by text query.
    /// 隔离 episode 对召回面不可见（#47）。
    pub async fn search_episodic(&self, query: &str, limit: usize) -> Result<Vec<Episode>, String> {
        let mut eps = self.episodic.search(query, limit).await?;
        filter_quarantined_episodes(&mut eps);
        Ok(eps)
    }

    /// Delete all episodes for a session. Also removes corresponding
    /// entries from the vector store.
    pub async fn delete_episode_session(&self, session_key: &str) -> Result<usize, String> {
        // Collect episode IDs before deleting the session.
        let episodes = self.episodic.get_session(session_key).await?;
        let ids: Vec<String> = episodes.iter().map(|e| e.id.clone()).collect();

        let count = self.episodic.delete_session(session_key).await?;

        // Remove from vector store.
        // 守卫纪律（BUG-20261119-201，BUG-20261114-032 家族）：delete_entry
        // 命中时做全量重写持久化文件的同步 IO，不在 manager 读守卫内跑——
        // 外提 Arc（同 forget / patch_vector_entry 形态）。
        if !ids.is_empty()
            && let Some(vs) = self.vector_store_cloned()
        {
            for id in &ids {
                vs.delete_entry(id);
            }
        }

        Ok(count)
    }

    /// Cleanup episodes older than the given number of days. Also removes
    /// corresponding entries from the vector store.
    pub async fn cleanup_episodic(&self, older_than_days: usize) -> Result<usize, String> {
        // 防御纵深（R735）：工具入口已钳，此处兜底其余调用方——usize→i64
        // 回绕负值 = cutoff 落未来（全删），巨值 = Duration::days panic；
        // 上界单一真相源 time_bounds::MAX_AGE_DAYS。
        let cutoff = chrono::Local::now()
            - chrono::Duration::days(
                older_than_days.min(nemesis_utils::time_bounds::MAX_AGE_DAYS as usize) as i64,
            );
        // Collect IDs that will be removed so we can also clean vector store.
        let sessions = self.episodic.list_sessions().await?;
        let mut ids_to_remove = Vec::new();
        for session_key in &sessions {
            let episodes = self.episodic.get_session(session_key).await?;
            for ep in &episodes {
                if ep.timestamp <= cutoff {
                    ids_to_remove.push(ep.id.clone());
                }
            }
        }

        let count = self.episodic.cleanup(older_than_days).await?;

        // Remove from vector store.
        // 守卫纪律（BUG-20261119-201，BUG-20261114-032 家族）：同
        // delete_episode_session——外提 Arc，同步重写 IO 不在读守卫内跑。
        if !ids_to_remove.is_empty()
            && let Some(vs) = self.vector_store_cloned()
        {
            for id in &ids_to_remove {
                vs.delete_entry(id);
            }
        }

        Ok(count)
    }

    /// Delete a single memory entry by ID across all stores (episodic + vector).
    pub async fn delete_by_id(&self, id: &str) -> Result<bool, String> {
        let mut found = false;
        // Delete from episodic store
        if self.episodic.delete_by_id(id).await? {
            found = true;
        }
        // Delete from vector store.
        // 守卫纪律（BUG-20261119-201，BUG-20261114-032 家族）：外提 Arc——
        // delete_entry 命中时做全量重写持久化文件的同步 IO，不在读守卫内跑。
        if let Some(vs) = self.vector_store_cloned()
            && vs.delete_entry(id)
        {
            found = true;
        }
        // BUG-20261130-071：通用 store（keyword 侧）同 id 副本一并删——
        // 此前只删 episodic 文件 + vector 镜像。以 Episodic 类型存入通用
        // store 的条目在 memory_tools 分诊处按 typ 走 episodic 专删通路
        //（get() 命中只说明向量 fallback 可见，不代表本体在 episodic 文件），
        // keyword 副本幸存：get（keyword 优先）与 search 的 keyword
        // fallback 仍能召回，工具却报「已删除」。id 未命中时 Ok(false)
        // 无副作用；命中即走 MemoryStore::delete 的 forget 语义（archive
        // sidecar 由实现自管）。
        if self.store.delete(id).await? {
            found = true;
        }
        Ok(found)
    }

    /// Get episodic store stats (session_count, episode_count).
    pub async fn episodic_stats(&self) -> Result<(usize, usize), String> {
        let sessions = self.episodic.session_count().await?;
        let episodes = self.episodic.episode_count().await?;
        Ok((sessions, episodes))
    }

    /// List all episodic session keys.
    pub async fn list_episodic_sessions(&self) -> Result<Vec<String>, String> {
        self.episodic.list_sessions().await
    }

    // -- 隔离管理面（#47 记忆投毒隔离；WSAPI entries.quarantine_* 消费）-----

    /// 隔离条目清单（管理面）：[`Self::list_all_entries`] 合并视图 +
    /// quarantine 章过滤（`is_quarantined` fail-closed——章损坏也在列）。
    /// 与召回面过滤不同，这里就是「看隔离区」的管理视图，不做二次脱敏。
    pub async fn list_quarantined(&self) -> Result<Vec<Entry>, String> {
        let all = self.list_all_entries().await?;
        Ok(all
            .into_iter()
            .filter(|e| crate::quarantine::is_quarantined(&e.metadata))
            .collect())
    }

    /// 放行一条隔离的 general/vector 记忆：摘章 + [`Self::update_entry`]
    /// （keyword store 整体替换 + vector 镜像 metadata patch，正文未变不重
    /// 嵌入）。keyword store 缺席（生产 per-run 内存态常态）时 vector 镜像
    /// 兜底——update 的 delete+store 形态对缺席条目自动落 insert。
    ///
    /// 返回被摘除的章（`None` = 条目不存在）；条目在但未隔离 = Err（诚实
    /// 拒绝，不伪装放行成功）。放行面是唯一能越过 `get()` 隔离过滤的面。
    pub async fn release_quarantined(
        &self,
        id: &str,
    ) -> Result<Option<crate::quarantine::QuarantineRecord>, String> {
        let mut entry = match self.store.get(id).await? {
            Some(e) => e,
            None => {
                // keyword store 缺：vector 镜像兜底（get_by_id 原始读，
                // 无 recall 过滤）。守卫纪律同 get()：Arc 外提。
                let vs = self.vector_store_cloned();
                match vs.as_ref().and_then(|v| v.get_by_id(id)) {
                    Some(ve) => Entry {
                        id: ve.id,
                        typ: parse_memory_type_from_str(&ve.entry_type),
                        content: ve.content,
                        metadata: ve.metadata,
                        tags: ve.tags,
                        score: Some(ve.score),
                        created_at: chrono::DateTime::parse_from_rfc3339(&ve.created_at)
                            .map(|dt| dt.with_timezone(&chrono::Local))
                            .unwrap_or_else(|_| chrono::Local::now()),
                        updated_at: chrono::DateTime::parse_from_rfc3339(&ve.updated_at)
                            .map(|dt| dt.with_timezone(&chrono::Local))
                            .unwrap_or_else(|_| chrono::Local::now()),
                    },
                    None => return Ok(None),
                }
            }
        };
        if !crate::quarantine::is_quarantined(&entry.metadata) {
            return Err(format!("entry {id} is not quarantined"));
        }
        let record = crate::quarantine::parse_quarantine(&entry.metadata);
        crate::quarantine::unmark_quarantine(&mut entry.metadata);
        entry.updated_at = chrono::Local::now();
        self.update_entry(entry).await?;
        Ok(record)
    }

    /// 隔离 episode 清单（管理面）：全 session 扫描 + 章过滤（低频管理
    /// 操作，逐 session 读全量可承受）。
    pub async fn list_quarantined_episodes(&self) -> Result<Vec<Episode>, String> {
        let mut out = Vec::new();
        for session_key in self.episodic.list_sessions().await? {
            for ep in self.episodic.get_session(&session_key).await? {
                if crate::quarantine::is_quarantined(&ep.metadata) {
                    out.push(ep);
                }
            }
        }
        Ok(out)
    }

    /// 放行一条隔离 episode：`delete_by_id` 删旧行 + 同 id vector 镜像
    /// 删除 + 摘章后以**新 id** 重 append（episode 行不可原位改；重嵌入
    /// 可接受——管理面低频操作；append_episode 会重建 vector 镜像）。
    ///
    /// 返回被摘除的章（`None` = 条目不存在）；在但未隔离 = Err（同
    /// [`Self::release_quarantined`] 口径）。
    pub async fn release_quarantined_episode(
        &self,
        id: &str,
    ) -> Result<Option<crate::quarantine::QuarantineRecord>, String> {
        // 全 session 扫描定位（id → episode）。
        let mut found: Option<Episode> = None;
        for session_key in self.episodic.list_sessions().await? {
            for ep in self.episodic.get_session(&session_key).await? {
                if ep.id == id {
                    found = Some(ep);
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let Some(mut episode) = found else {
            return Ok(None);
        };
        if !crate::quarantine::is_quarantined(&episode.metadata) {
            return Err(format!("episode {id} is not quarantined"));
        }
        let record = crate::quarantine::parse_quarantine(&episode.metadata);
        crate::quarantine::unmark_quarantine(&mut episode.metadata);

        // 删旧行 + 同 id vector 镜像（守卫纪律同 delete_by_id：外提 Arc）。
        self.episodic.delete_by_id(id).await?;
        if let Some(vs) = self.vector_store_cloned() {
            vs.delete_entry(id);
        }

        // 新 id 重 append。
        episode.id = uuid::Uuid::new_v4().to_string();
        episode.timestamp = chrono::Local::now();
        self.append_episode(episode).await?;
        Ok(record)
    }

    // -- Graph operations --------------------------------------------------

    /// Add a knowledge-graph triple.
    pub async fn add_triple(&self, triple: GraphTriple) -> Result<(), String> {
        self.graph.add_triple(triple).await
    }

    /// Add or update a graph entity.
    pub async fn upsert_entity(&self, entity: GraphEntity) -> Result<(), String> {
        self.graph.upsert_entity(entity).await
    }

    /// Query the knowledge graph using BFS from a given entity.
    pub async fn query_graph(
        &self,
        start_entity: &str,
        max_depth: usize,
    ) -> Result<GraphQueryResult, String> {
        self.graph.query_bfs(start_entity, max_depth).await
    }

    /// Search the knowledge graph by text query.
    pub async fn search_graph(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<GraphTriple>, String> {
        self.graph.search(query, limit).await
    }

    /// Delete a graph entity and all related triples.
    pub async fn delete_graph_entity(&self, name: &str) -> Result<(), String> {
        self.graph.delete_entity(name).await
    }

    /// Get a graph entity by name.
    pub async fn get_graph_entity(&self, name: &str) -> Result<Option<GraphEntity>, String> {
        self.graph.get_entity(name).await
    }

    /// Query triples matching subject/predicate/object filters.
    pub async fn query_graph_triples(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
    ) -> Result<Vec<GraphTriple>, String> {
        self.graph.query_triples(subject, predicate, object).await
    }

    /// Get all related triples within depth hops via BFS.
    pub async fn get_related_triples(
        &self,
        entity_name: &str,
        depth: usize,
    ) -> Result<Vec<GraphTriple>, String> {
        self.graph.get_related(entity_name, depth).await
    }

    /// Get a reference to the underlying episodic store.
    pub fn get_episodic_store(&self) -> &Arc<dyn EpisodicStore> {
        &self.episodic
    }

    /// Get a reference to the underlying graph store.
    pub fn get_graph_store(&self) -> &Arc<dyn GraphStore> {
        &self.graph
    }

    /// Get graph store stats (entity_count, triple_count).
    pub async fn graph_stats(&self) -> Result<(usize, usize), String> {
        let entities = self.graph.entity_count().await?;
        let triples = self.graph.triple_count().await?;
        Ok((entities, triples))
    }
}

// ---------------------------------------------------------------------------
// Conversion helpers
// ---------------------------------------------------------------------------

/// Parse a memory type string, defaulting to LongTerm for unknown values.
fn parse_memory_type_from_str(s: &str) -> MemoryType {
    match s {
        "short_term" => MemoryType::ShortTerm,
        "long_term" | "" => MemoryType::LongTerm,
        "episodic" => MemoryType::Episodic,
        "graph" => MemoryType::Graph,
        "daily" => MemoryType::Daily,
        _ => MemoryType::LongTerm,
    }
}

/// 隔离过滤（episodic 召回面）：剔除带 quarantine 章的 episode。
fn filter_quarantined_episodes(eps: &mut Vec<Episode>) {
    let before = eps.len();
    eps.retain(|e| !crate::quarantine::is_quarantined(&e.metadata));
    if eps.len() != before {
        tracing::debug!(
            dropped = before - eps.len(),
            "[Memory] quarantined episodes filtered from recall result"
        );
    }
}

#[cfg(test)]
mod extra_tests;

#[cfg(test)]
mod w2c_tests;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
