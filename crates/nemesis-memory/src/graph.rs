//! Knowledge graph store with entity-relation triples and BFS query.
//!
//! The graph stores triples of the form `(subject, predicate, object)` with
//! optional metadata and confidence scores. Queries use breadth-first search
//! starting from a given entity to traverse the graph.
//!
//! When configured with a persistence directory via [`InMemoryGraphStore::with_persistence`],
//! entities and triples are saved as JSONL files (`entities.jsonl` and `triples.jsonl`)
//! and reloaded on startup, mirroring the Go `graph.Store` implementation.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use async_trait::async_trait;
use chrono::{DateTime, Local};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// A knowledge-graph triple: subject --predicate--> object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphTriple {
    /// Subject entity name.
    pub subject: String,
    /// Relationship / predicate label.
    pub predicate: String,
    /// Object entity name.
    pub object: String,
    /// Arbitrary metadata attached to the relationship.
    /// BTreeMap：Triple 直接 `serde_json::to_string` 落盘 jsonl（write_entities/
    /// write_triples 全量重写），HashMap 每进程随机种子 → 行内键序随实例漂移
    ///（BUG-20261122-045）。
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Confidence score in [0, 1].
    #[serde(default)]
    pub confidence: f64,
    /// When this triple was created.
    pub created_at: DateTime<Local>,
}

impl GraphTriple {
    /// Create a new triple with current timestamp.
    pub fn new(subject: String, predicate: String, object: String) -> Self {
        Self {
            subject,
            predicate,
            object,
            metadata: BTreeMap::new(),
            confidence: 1.0,
            created_at: Local::now(),
        }
    }

    /// Builder-style method to set confidence score.
    pub fn with_confidence(mut self, confidence: f64) -> Self {
        self.confidence = confidence;
        self
    }
}

/// An entity node in the knowledge graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEntity {
    /// Entity name (unique key within the graph).
    pub name: String,
    /// Entity type label, e.g. "person", "concept", "tool".
    #[serde(rename = "type")]
    pub typ: String,
    /// Arbitrary properties.
    /// BTreeMap：同 Triple.metadata——直接序列化落盘 jsonl，键序确定性
    ///（BUG-20261122-045）。
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
    /// When this entity was created.
    pub created_at: DateTime<Local>,
}

impl GraphEntity {
    /// Create a new entity with current timestamp.
    pub fn new(name: String, typ: String) -> Self {
        Self {
            name,
            typ,
            properties: BTreeMap::new(),
            created_at: Local::now(),
        }
    }
}

/// A single hop in a graph traversal path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathHop {
    pub subject: String,
    pub predicate: String,
    pub object: String,
    pub confidence: f64,
}

/// Result of a BFS graph query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphQueryResult {
    /// Discovered paths (each path is a sequence of hops).
    pub paths: Vec<Vec<PathHop>>,
    /// Entities discovered during traversal.
    pub entities: Vec<GraphEntity>,
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Async interface for a knowledge-graph backend.
#[async_trait]
pub trait GraphStore: Send + Sync {
    /// Add a triple to the graph.
    async fn add_triple(&self, triple: GraphTriple) -> Result<(), String>;

    /// Add or update an entity.
    async fn upsert_entity(&self, entity: GraphEntity) -> Result<(), String>;

    /// Remove a specific triple.
    async fn remove_triple(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
    ) -> Result<bool, String>;

    /// Look up an entity by name.
    async fn get_entity(&self, name: &str) -> Result<Option<GraphEntity>, String>;

    /// Query the graph starting from `start_entity`, traversing up to
    /// `max_depth` hops. Returns all discovered paths.
    async fn query_bfs(
        &self,
        start_entity: &str,
        max_depth: usize,
    ) -> Result<GraphQueryResult, String>;

    /// List all triples involving a given entity (as either subject or object).
    async fn list_triples(&self, entity: &str) -> Result<Vec<GraphTriple>, String>;

    /// Search triples by text query across subject, predicate, and object fields.
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<GraphTriple>, String>;

    /// Delete an entity and all triples that reference it.
    async fn delete_entity(&self, name: &str) -> Result<(), String>;

    /// Query triples matching the given subject, predicate, and/or object.
    /// Empty strings act as wildcards.
    async fn query_triples(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
    ) -> Result<Vec<GraphTriple>, String>;

    /// Get all related triples within depth hops using BFS.
    async fn get_related(
        &self,
        entity_name: &str,
        depth: usize,
    ) -> Result<Vec<GraphTriple>, String>;

    /// Return the number of entities stored.
    async fn entity_count(&self) -> Result<usize, String>;

    /// Return the number of triples stored.
    async fn triple_count(&self) -> Result<usize, String>;
}

// ---------------------------------------------------------------------------
// InMemoryGraphStore
// ---------------------------------------------------------------------------

/// Thread-safe in-memory graph store backed by `DashMap`.
///
/// Optionally persists data to disk as JSONL files when a persistence
/// directory is configured via [`InMemoryGraphStore::with_persistence`].
/// On construction, existing data is loaded from `entities.jsonl` and
/// `triples.jsonl`. Every mutation (upsert, add, remove, delete) triggers
/// an atomic rewrite of the corresponding file.
///
/// 键归一策略：所有 map 键（entity 名、triple 索引键）
/// 一律小写归一，任何大小写形态的查询命中同一份数据；`GraphEntity.name` /
/// `GraphTriple.subject/object` 字段保留原始大小写供展示与持久化。
pub struct InMemoryGraphStore {
    /// Entity name（小写归一键） -> GraphEntity。
    entities: DashMap<String, GraphEntity>,
    /// All triples stored as a flat list (indexed by lowercased subject).
    triples_by_subject: DashMap<String, Vec<GraphTriple>>,
    /// Secondary index: lowercased object -> triples where this is the object.
    triples_by_object: DashMap<String, Vec<GraphTriple>>,
    /// Optional directory for JSONL persistence.
    persistence_dir: Option<PathBuf>,
    /// Ensures data is loaded from disk at most once.
    load_once: OnceLock<()>,
    /// persist 串行锁（横扫八期补网）：persist 的 tmp 文件名是
    /// 固定的（`entities.jsonl.tmp`/`triples.jsonl.tmp`），并发 persist 互踩
    /// 同一 tmp ⇒ rename 出交错坏文件。manager 单例被主 loop/项目 loop/集群
    /// B 端共享，变更入口并发面真实。锁取在 persist 本体内，变更方法结构上
    /// 不可能忘锁；persist_all 持锁调 *_locked 内部版（Mutex 非重入）。
    persist_lock: parking_lot::Mutex<()>,
    /// entities.jsonl 整体加载失败降级旗标：置位后冻结该文件的覆写
    /// （空索引覆写会把磁盘历史整体覆没——数据销毁面）。内存变更照常
    /// 生效，持久化等下次启动文件可读后自然恢复。
    entities_load_failed: std::sync::atomic::AtomicBool,
    /// triples.jsonl 整体加载失败降级旗标（语义同上）。
    triples_load_failed: std::sync::atomic::AtomicBool,
    /// entities.jsonl 加载时解析失败行的留档（rewrite 时写回，坏行不
    /// 静默消失——持久层不因无关改写丢历史；坏行不可查询，留存无害）。
    unloaded_entity_lines: parking_lot::RwLock<Vec<String>>,
    /// triples.jsonl 加载时解析失败行的留档（语义同上）。
    unloaded_triple_lines: parking_lot::RwLock<Vec<String>>,
}

impl InMemoryGraphStore {
    /// Create a new in-memory graph store without disk persistence.
    pub fn new() -> Self {
        Self {
            entities: DashMap::new(),
            triples_by_subject: DashMap::new(),
            triples_by_object: DashMap::new(),
            persistence_dir: None,
            load_once: OnceLock::new(),
            persist_lock: parking_lot::Mutex::new(()),
            entities_load_failed: std::sync::atomic::AtomicBool::new(false),
            triples_load_failed: std::sync::atomic::AtomicBool::new(false),
            unloaded_entity_lines: parking_lot::RwLock::new(Vec::new()),
            unloaded_triple_lines: parking_lot::RwLock::new(Vec::new()),
        }
    }

    /// Builder method to enable disk persistence.
    ///
    /// When set, the store will load existing data from `dir/entities.jsonl`
    /// and `dir/triples.jsonl` on first access, and rewrite those files
    /// after every mutation. The directory is created lazily on first write.
    pub fn with_persistence(mut self, dir: PathBuf) -> Self {
        self.persistence_dir = Some(dir);
        self
    }

    // -- Persistence helpers ------------------------------------------------

    /// Ensure data has been loaded from disk (runs at most once).
    fn ensure_loaded(&self) {
        if let Some(ref dir) = self.persistence_dir {
            self.load_once.get_or_init(|| {
                // Errors are logged and swallowed -- only the failing file's side
                // starts empty (and its rewrite is frozen), see load_from_disk.
                if let Err(e) = self.load_from_disk(dir) {
                    tracing::warn!("[GraphStore] failed to load from disk: {e}");
                }
            });
        }
    }

    /// Read entities and triples from JSONL files in `dir`.
    ///
    /// 加载语义（数据保全优先，与 vector store 同型）：文件整体不可读
    /// → 置位对应降级旗标并返回 Err（后续该文件覆写冻结）；单行解析
    /// 失败 → 原始行留档（rewrite 时写回，不静默消失）。
    ///
    /// 两个文件各自独立加载（互不牵连）：任一侧失败只冻结该文件，另一侧
    /// 照常进内存——「未加载 + 未冻结」= 空索引覆写销毁该文件历史。
    fn load_from_disk(&self, dir: &Path) -> Result<(), String> {
        // BUG-20261222-004：两文件独立加载互不早退（旧实现 entities 读失败 `?`
        // 早退，triples 未进内存却未冻结，首个 triple 变更即覆写销毁历史）。
        let mut errs: Vec<String> = Vec::new();
        if let Err(e) = self.load_entities_file(&dir.join("entities.jsonl")) {
            errs.push(e);
        }
        if let Err(e) = self.load_triples_file(&dir.join("triples.jsonl")) {
            errs.push(e);
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("; "))
        }
    }

    /// 加载单个 `entities.jsonl`（文件不存在 = 空库，非失败）。
    fn load_entities_file(&self, path: &Path) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        let data = std::fs::read_to_string(path).map_err(|e| {
            self.entities_load_failed
                .store(true, std::sync::atomic::Ordering::Relaxed);
            format!("entities.jsonl unreadable (rewrite frozen): {e}")
        })?;
        for line in data.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<GraphEntity>(trimmed) {
                Ok(entity) => {
                    let key = entity.name.to_lowercase();
                    self.entities.insert(key, entity);
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        path = %path.display(),
                        "[GraphStore] unparsable entity line kept on disk at load"
                    );
                    self.unloaded_entity_lines.write().push(trimmed.to_string());
                }
            }
        }
        Ok(())
    }

    /// 加载单个 `triples.jsonl`（文件不存在 = 空库，非失败）。
    fn load_triples_file(&self, path: &Path) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        let data = std::fs::read_to_string(path).map_err(|e| {
            self.triples_load_failed
                .store(true, std::sync::atomic::Ordering::Relaxed);
            format!("triples.jsonl unreadable (rewrite frozen): {e}")
        })?;
        for line in data.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<GraphTriple>(trimmed) {
                Ok(triple) => {
                    // 键统一小写归一，与 add_triple 同源。
                    let subject = triple.subject.to_lowercase();
                    let object = triple.object.to_lowercase();

                    self.triples_by_subject
                        .entry(subject)
                        .or_default()
                        .push(triple.clone());

                    self.triples_by_object
                        .entry(object)
                        .or_default()
                        .push(triple);
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        path = %path.display(),
                        "[GraphStore] unparsable triple line kept on disk at load"
                    );
                    self.unloaded_triple_lines.write().push(trimmed.to_string());
                }
            }
        }
        Ok(())
    }

    /// Write all entities to `entities.jsonl` using atomic write.
    ///
    /// Atomic write: data is first written to a `.tmp` file, then renamed
    /// to the final path. This prevents partial writes on crash.
    fn persist_entities(&self) -> Result<(), String> {
        let _serial = self.persist_lock.lock();
        self.persist_entities_locked()
    }

    /// persist_entities 本体（调用方持 [`Self::persist_lock`]，Mutex 非重入）。
    fn persist_entities_locked(&self) -> Result<(), String> {
        // 降级冻结：加载失败的文件禁止全量覆写（空/部分索引覆写会把
        // 磁盘历史整体覆没）。内存变更已生效，磁盘保持原样，下次启动
        // 文件可读即自然恢复。Ok 而非 Err——业务操作本身成功，只是
        // 持久化降级（Err 会让调用方把变更当失败）。
        if self
            .entities_load_failed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            tracing::warn!(
                "[GraphStore] entities rewrite skipped: file failed to load at startup \
                 (full overwrite would destroy unloaded history)"
            );
            return Ok(());
        }
        let dir = self.persistence_dir.as_ref().ok_or("no persistence dir")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("graph: create dir: {e}"))?;

        let final_path = dir.join("entities.jsonl");

        // 唯一临时名权威 helper（旧固定 `entities.jsonl.tmp`
        // 双写者同名互踩可产损坏文件；helper 内建 flush+sync+失败清理）。
        // 任一条目序列化失败 = 整体重写放弃（活文件不动，与旧语义一致且
        // 不再残留半截 tmp）。留档行（加载时解析失败）先行写回。
        let mut body = String::new();
        for raw in self.unloaded_entity_lines.read().iter() {
            body.push_str(raw);
            body.push('\n');
        }
        for entry in self.entities.iter() {
            let json = serde_json::to_string(entry.value())
                .map_err(|e| format!("graph: serialize entity: {e}"))?;
            body.push_str(&json);
            body.push('\n');
        }
        nemesis_utils::file::write_file_atomic(
            &final_path.to_string_lossy(),
            body.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("graph: write entities: {e}"))?;

        Ok(())
    }

    /// Write all triples to `triples.jsonl` using atomic write.
    fn persist_triples(&self) -> Result<(), String> {
        let _serial = self.persist_lock.lock();
        self.persist_triples_locked()
    }

    /// persist_triples 本体（调用方持 [`Self::persist_lock`]，Mutex 非重入）。
    fn persist_triples_locked(&self) -> Result<(), String> {
        // 降级冻结（语义同 persist_entities_locked）。
        if self
            .triples_load_failed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            tracing::warn!(
                "[GraphStore] triples rewrite skipped: file failed to load at startup \
                 (full overwrite would destroy unloaded history)"
            );
            return Ok(());
        }
        let dir = self.persistence_dir.as_ref().ok_or("no persistence dir")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("graph: create dir: {e}"))?;

        let final_path = dir.join("triples.jsonl");

        // 唯一临时名权威 helper（同 persist_entities_locked）。
        // 去重语义不变：同一 (subject, predicate, object) 只落一行。
        // 留档行（加载时解析失败）先行写回。
        let mut body = String::new();
        for raw in self.unloaded_triple_lines.read().iter() {
            body.push_str(raw);
            body.push('\n');
        }
        let mut seen: HashSet<(String, String, String)> = HashSet::new();
        for entry in self.triples_by_subject.iter() {
            for t in entry.value().iter() {
                let key = (t.subject.clone(), t.predicate.clone(), t.object.clone());
                if seen.insert(key) {
                    let json = serde_json::to_string(t)
                        .map_err(|e| format!("graph: serialize triple: {e}"))?;
                    body.push_str(&json);
                    body.push('\n');
                }
            }
        }
        nemesis_utils::file::write_file_atomic(
            &final_path.to_string_lossy(),
            body.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("graph: write triples: {e}"))?;

        Ok(())
    }

    /// Persist both entities and triples（单次持锁罩两文件，锁内调 *_locked
    /// 内部版）。
    fn persist_all(&self) -> Result<(), String> {
        let _serial = self.persist_lock.lock();
        self.persist_entities_locked()?;
        self.persist_triples_locked()
    }
}

impl Default for InMemoryGraphStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl GraphStore for InMemoryGraphStore {
    async fn add_triple(&self, triple: GraphTriple) -> Result<(), String> {
        self.ensure_loaded();

        // 键统一小写归一：索引键小写，值保留原始大小写。
        let subject = triple.subject.to_lowercase();
        let object = triple.object.to_lowercase();

        // BUG-20261209-032: 内存侧幂等去重——同一 (subject, predicate,
        // object) 已存在则跳过 push（raw-case 比较与 persist 写盘面 seen
        // 去重键同源，keep-first 语义对齐）。旧形态无条件 push，重复 add
        // 在内存累积副本 → query_bfs 路径重复展示；写盘面 seen 去重只保证
        // 磁盘单行，内存/磁盘不变量失配（副本重启自愈）。查重与 push 同持
        // subject 分片写锁（原子，防并发双 push）；self-loop（s==o）第一
        // 块先 drop 守卫再进 object 索引，避免 DashMap 同分片重入死锁。
        let duplicate = {
            let mut vec = self.triples_by_subject.entry(subject).or_default();
            let dup = vec.iter().any(|t| {
                t.subject == triple.subject
                    && t.predicate == triple.predicate
                    && t.object == triple.object
            });
            if !dup {
                vec.push(triple.clone());
            }
            dup
        };

        if !duplicate {
            self.triples_by_object
                .entry(object)
                .or_default()
                .push(triple);
        }

        if self.persistence_dir.is_some()
            && let Err(e) = self.persist_triples()
        {
            tracing::warn!("[GraphStore] persist_triples failed: {e}");
        }

        Ok(())
    }

    async fn upsert_entity(&self, entity: GraphEntity) -> Result<(), String> {
        self.ensure_loaded();

        // 键统一小写归一，与 load_from_disk 同源。
        let key = entity.name.to_lowercase();
        self.entities.insert(key, entity);

        if self.persistence_dir.is_some()
            && let Err(e) = self.persist_entities()
        {
            tracing::warn!("[GraphStore] persist_entities failed: {e}");
        }

        Ok(())
    }

    async fn remove_triple(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
    ) -> Result<bool, String> {
        self.ensure_loaded();

        // 键统一小写归一；值匹配与 query_triples 的
        // lowercase 比较语义对齐（任何大小写形态定位同一条 triple）。
        let subject_key = subject.to_lowercase();
        let object_key = object.to_lowercase();
        let pred_lower = predicate.to_lowercase();

        let mut removed = false;

        if let Some(mut triples) = self.triples_by_subject.get_mut(&subject_key) {
            let before = triples.len();
            triples.retain(|t| {
                !(t.predicate.to_lowercase() == pred_lower && t.object.to_lowercase() == object_key)
            });
            removed = triples.len() < before;
        }

        if let Some(mut triples) = self.triples_by_object.get_mut(&object_key) {
            triples.retain(|t| {
                !(t.subject.to_lowercase() == subject_key
                    && t.predicate.to_lowercase() == pred_lower)
            });
        }

        if removed
            && self.persistence_dir.is_some()
            && let Err(e) = self.persist_triples()
        {
            tracing::warn!("[GraphStore] persist_triples failed: {e}");
        }

        Ok(removed)
    }

    async fn get_entity(&self, name: &str) -> Result<Option<GraphEntity>, String> {
        self.ensure_loaded();
        let key = name.to_lowercase();
        Ok(self.entities.get(&key).map(|r| r.value().clone()))
    }

    async fn query_bfs(
        &self,
        start_entity: &str,
        max_depth: usize,
    ) -> Result<GraphQueryResult, String> {
        self.ensure_loaded();

        let mut paths: Vec<Vec<PathHop>> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut discovered_entities: Vec<GraphEntity> = Vec::new();

        // BFS queue: (current_entity, path_so_far)。键统一小写归一
        // start 与邻居都以小写键查表/去重，PathHop
        // 值保留 triple 原始大小写供展示。
        let start = start_entity.to_lowercase();
        let mut queue: VecDeque<(String, Vec<PathHop>)> = VecDeque::new();
        queue.push_back((start.clone(), Vec::new()));
        visited.insert(start.clone());

        // Include the start entity if it exists.
        if let Some(e) = self.entities.get(&start) {
            discovered_entities.push(e.value().clone());
        }

        while let Some((current, path)) = queue.pop_front() {
            if path.len() >= max_depth {
                continue;
            }

            // Find all outgoing triples from `current`.
            if let Some(triples) = self.triples_by_subject.get(&current) {
                for triple in triples.iter() {
                    let mut new_path = path.clone();
                    new_path.push(PathHop {
                        subject: triple.subject.clone(),
                        predicate: triple.predicate.clone(),
                        object: triple.object.clone(),
                        confidence: triple.confidence,
                    });
                    paths.push(new_path.clone());

                    let neighbor = triple.object.to_lowercase();
                    if !visited.contains(&neighbor) {
                        visited.insert(neighbor.clone());
                        if let Some(e) = self.entities.get(&neighbor) {
                            discovered_entities.push(e.value().clone());
                        }
                        queue.push_back((neighbor, new_path));
                    }
                }
            }
        }

        Ok(GraphQueryResult {
            paths,
            entities: discovered_entities,
        })
    }

    async fn list_triples(&self, entity: &str) -> Result<Vec<GraphTriple>, String> {
        self.ensure_loaded();

        let mut result = Vec::new();
        let mut seen: HashSet<(String, String, String)> = HashSet::new();

        // 键统一小写归一。
        let entity_key = entity.to_lowercase();

        // Triples where entity is the subject.
        if let Some(triples) = self.triples_by_subject.get(&entity_key) {
            for t in triples.iter() {
                let key = (t.subject.clone(), t.predicate.clone(), t.object.clone());
                if seen.insert(key) {
                    result.push(t.clone());
                }
            }
        }

        // Triples where entity is the object.
        if let Some(triples) = self.triples_by_object.get(&entity_key) {
            for t in triples.iter() {
                let key = (t.subject.clone(), t.predicate.clone(), t.object.clone());
                if seen.insert(key) {
                    result.push(t.clone());
                }
            }
        }

        Ok(result)
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<GraphTriple>, String> {
        self.ensure_loaded();

        let limit = if limit == 0 { 20 } else { limit };
        let query_lower = query.to_lowercase();
        let mut results: Vec<GraphTriple> = Vec::new();

        // Collect all triples from both indices
        let mut seen: HashSet<(String, String, String)> = HashSet::new();

        for entry in self.triples_by_subject.iter() {
            for t in entry.value().iter() {
                if seen.insert((t.subject.clone(), t.predicate.clone(), t.object.clone()))
                    && (t.subject.to_lowercase().contains(&query_lower)
                        || t.predicate.to_lowercase().contains(&query_lower)
                        || t.object.to_lowercase().contains(&query_lower))
                {
                    results.push(t.clone());
                    if results.len() >= limit {
                        break;
                    }
                }
            }
            if results.len() >= limit {
                break;
            }
        }

        Ok(results)
    }

    async fn delete_entity(&self, name: &str) -> Result<(), String> {
        self.ensure_loaded();

        let name_lower = name.to_lowercase();

        // Remove entity
        // 加载留档的解析失败行不在此摘除（与 vector store 的 delete 不
        // 同——那边留档行 JSON 合法可按 id 再解析）：坏行无 id 可比对，
        // 且坏行不可查询（不复活成可见条目），rewrite 写回仅作磁盘留存。
        self.entities.remove(&name_lower);

        // Remove all triples where this entity is subject or object.
        // Collect the triples to remove first.
        let triples_to_remove: Vec<(String, String, String)> = {
            let mut to_remove = Vec::new();
            if let Some(triples) = self.triples_by_subject.get(&name_lower) {
                for t in triples.iter() {
                    to_remove.push((t.subject.clone(), t.predicate.clone(), t.object.clone()));
                }
            }
            if let Some(triples) = self.triples_by_object.get(&name_lower) {
                for t in triples.iter() {
                    to_remove.push((t.subject.clone(), t.predicate.clone(), t.object.clone()));
                }
            }
            to_remove
        };

        for (subject, predicate, object) in triples_to_remove {
            // Remove from subject index（键小写归一，
            // 收集到的 subject/object 是原始大小写值，查索引键必须归一）。
            let subject_key = subject.to_lowercase();
            let object_key = object.to_lowercase();
            if let Some(mut triples) = self.triples_by_subject.get_mut(&subject_key) {
                triples.retain(|t| !(t.predicate == predicate && t.object == object));
            }
            // Remove from object index
            if let Some(mut triples) = self.triples_by_object.get_mut(&object_key) {
                triples.retain(|t| !(t.subject == subject && t.predicate == predicate));
            }
        }

        if self.persistence_dir.is_some()
            && let Err(e) = self.persist_all()
        {
            tracing::warn!("[GraphStore] persist_all failed: {e}");
        }

        Ok(())
    }

    async fn query_triples(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
    ) -> Result<Vec<GraphTriple>, String> {
        self.ensure_loaded();

        let mut results = Vec::new();
        let mut seen: HashSet<(String, String, String)> = HashSet::new();

        // Iterate all triples from the subject index
        for entry in self.triples_by_subject.iter() {
            for t in entry.value().iter() {
                if seen.insert((t.subject.clone(), t.predicate.clone(), t.object.clone())) {
                    if !subject.is_empty() && t.subject.to_lowercase() != subject.to_lowercase() {
                        continue;
                    }
                    if !predicate.is_empty()
                        && t.predicate.to_lowercase() != predicate.to_lowercase()
                    {
                        continue;
                    }
                    if !object.is_empty() && t.object.to_lowercase() != object.to_lowercase() {
                        continue;
                    }
                    results.push(t.clone());
                }
            }
        }

        Ok(results)
    }

    async fn get_related(
        &self,
        entity_name: &str,
        depth: usize,
    ) -> Result<Vec<GraphTriple>, String> {
        self.ensure_loaded();

        let depth = if depth == 0 { 1 } else { depth };
        let entity_lower = entity_name.to_lowercase();

        let mut visited: HashSet<String> = HashSet::new();
        let mut results: Vec<GraphTriple> = Vec::new();
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();

        visited.insert(entity_lower.clone());
        queue.push_back((entity_lower, 0));

        while let Some((current, current_depth)) = queue.pop_front() {
            if current_depth >= depth {
                continue;
            }

            // Find triples where current is the subject
            if let Some(triples) = self.triples_by_subject.get(&current) {
                for t in triples.iter() {
                    let neighbor = t.object.to_lowercase();
                    results.push(t.clone());
                    if !visited.contains(&neighbor) {
                        visited.insert(neighbor.clone());
                        queue.push_back((neighbor, current_depth + 1));
                    }
                }
            }

            // Find triples where current is the object
            if let Some(triples) = self.triples_by_object.get(&current) {
                for t in triples.iter() {
                    let neighbor = t.subject.to_lowercase();
                    results.push(t.clone());
                    if !visited.contains(&neighbor) {
                        visited.insert(neighbor.clone());
                        queue.push_back((neighbor, current_depth + 1));
                    }
                }
            }
        }

        // Deduplicate results
        let mut seen: HashSet<(String, String, String)> = HashSet::new();
        results.retain(|t| seen.insert((t.subject.clone(), t.predicate.clone(), t.object.clone())));

        Ok(results)
    }

    async fn entity_count(&self) -> Result<usize, String> {
        self.ensure_loaded();
        Ok(self.entities.len())
    }

    async fn triple_count(&self) -> Result<usize, String> {
        self.ensure_loaded();

        let mut count = 0;
        let mut seen: HashSet<(String, String, String)> = HashSet::new();
        for entry in self.triples_by_subject.iter() {
            for t in entry.value().iter() {
                if seen.insert((t.subject.clone(), t.predicate.clone(), t.object.clone())) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
