//! 分层价目表（在线更新，2026-08-31）。
//!
//! 查表优先级：**用户自定义 > 下载表 > 内置表**（编译期嵌入的 36 模型表
//! 保持离线兜底）。落位约定（对齐 catalog-cache-workspace-data 布局：
//! workspace/data = 派生数据）：
//!
//! ```text
//! {data_dir}/pricing_custom.json               用户自定义条目（可增删改）
//! {data_dir}/model_prices_downloaded.json      在线下载的 LiteLLM 全量转换表
//! {data_dir}/model_prices.meta.json            下载元数据（etag/fetched_at/来源/条数）
//! ```
//!
//! 健壮性契约：任一文件缺失 → 该层为空；**损坏（非法 JSON）→ warn + 该层
//! 置空并继续**（断网/解析失败降级 = 保留现有表继续用旧数据，绝不因价目
//! 表问题拖垮计价/用量链路——成本只是可观测性数据）。写盘全部 tmp+rename
//! 原子替换。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::models::ModelPricing;
use crate::pricing::PricingTable;
use crate::pricing_filter::MIN_FILTERED_ENTRIES;

const CUSTOM_FILE: &str = "pricing_custom.json";
const DOWNLOADED_FILE: &str = "model_prices_downloaded.json";
const META_FILE: &str = "model_prices.meta.json";

/// 下载元数据（ETag 增量请求 + UI 展示来源/时间）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PricingMeta {
    #[serde(default)]
    pub etag: Option<String>,
    /// Unix 秒。
    #[serde(default)]
    pub fetched_at: Option<i64>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub entry_count: usize,
    /// 上次拉取尝试结果旗标（BUG-20261227-070）：失败留痕会覆写
    /// source_url/fetched_at 为「尝试目标/时间」语义，与表格来源语义混写。
    /// Some(false)=最近一次网络拉取失败（source_url/fetched_at 届时是尝试
    /// 语义）；Some(true)=最近一次成功替换/import（provenance 语义）；
    /// None=旧版 meta 文件或无记录（provenance 语义）。
    #[serde(default)]
    pub last_attempt_ok: Option<bool>,
}

/// 内层三件套 + 查表索引（每次变更整体重建——条目量级千级，重建廉价）。
struct Layers {
    custom: Vec<ModelPricing>,
    downloaded: Option<Vec<ModelPricing>>,
    /// 自定义 model_id → index into custom。
    custom_idx: HashMap<String, usize>,
    /// 自定义 alias → index into custom。
    custom_alias_idx: HashMap<String, usize>,
    /// 自定义 model_id 的裸尾段（最后一段 `/` 后）→ index（条目侧
    /// bare-suffix：CLI/WSAPI 用户按配置名 `provider/model` 加价，运行时
    /// 模型名可能是裸 `model`——BUG-20261214-001 第二张脸）。
    custom_bare_idx: HashMap<String, usize>,
    /// 下载表 model_id/alias → index。
    downloaded_idx: HashMap<String, usize>,
    /// 下载表裸尾段 → index（同上）。
    downloaded_bare_idx: HashMap<String, usize>,
}

impl Layers {
    fn rebuild(custom: Vec<ModelPricing>, downloaded: Option<Vec<ModelPricing>>) -> Self {
        let mut custom_idx = HashMap::new();
        let mut custom_alias_idx = HashMap::new();
        let mut custom_bare_idx = HashMap::new();
        for (i, p) in custom.iter().enumerate() {
            custom_idx.entry(p.model_id.clone()).or_insert(i);
            for a in &p.aliases {
                custom_alias_idx.entry(a.clone()).or_insert(i);
            }
            let bare = p.model_id.rsplit('/').next().unwrap_or(p.model_id.as_str());
            if bare != p.model_id.as_str() {
                custom_bare_idx.entry(bare.to_string()).or_insert(i);
            }
        }
        let mut downloaded_idx = HashMap::new();
        let mut downloaded_bare_idx = HashMap::new();
        if let Some(entries) = &downloaded {
            for (i, p) in entries.iter().enumerate() {
                downloaded_idx.entry(p.model_id.clone()).or_insert(i);
                for a in &p.aliases {
                    downloaded_idx.entry(a.clone()).or_insert(i);
                }
                let bare = p.model_id.rsplit('/').next().unwrap_or(p.model_id.as_str());
                if bare != p.model_id.as_str() {
                    downloaded_bare_idx.entry(bare.to_string()).or_insert(i);
                }
            }
        }
        Self {
            custom,
            downloaded,
            custom_idx,
            custom_alias_idx,
            custom_bare_idx,
            downloaded_idx,
            downloaded_bare_idx,
        }
    }
}

/// 线程安全分层价目表。gateway/WSAPI/CLI 共享一个实例（DataStore 持有）。
pub struct PricingStore {
    data_dir: PathBuf,
    layers: RwLock<Layers>,
    meta: RwLock<PricingMeta>,
    /// 上次装载的层文件指纹（custom/downloaded mtime）。外部写者（CLI
    /// `model prices add/remove/import` 是独立进程，只写文件）改盘后，
    /// 读路径按指纹变化整体热载（BUG-20261214-001；同族先例 config mtime
    /// 重读 / hooks 内容比对）。
    loaded_fingerprint:
        RwLock<Option<(Option<std::time::SystemTime>, Option<std::time::SystemTime>)>>,
}

impl PricingStore {
    /// 打开（或初始化）分层价目表。`data_dir` 即 workspace/data 目录；
    /// 目录不存在自动创建。文件损坏按层降级（见模块注释契约）。
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(data_dir)
            .map_err(|e| format!("pricing store create_dir_all: {e}"))?;

        let custom = std::fs::read_to_string(data_dir.join(CUSTOM_FILE))
            .ok()
            .and_then(
                |raw| match serde_json::from_str::<Vec<ModelPricing>>(&raw) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        tracing::warn!("[PricingStore] {CUSTOM_FILE} 损坏，忽略自定义层: {e}");
                        None
                    }
                },
            )
            .unwrap_or_default();

        let downloaded = std::fs::read_to_string(data_dir.join(DOWNLOADED_FILE))
            .ok()
            .and_then(
                |raw| match serde_json::from_str::<Vec<ModelPricing>>(&raw) {
                    Ok(v) if !v.is_empty() => Some(v),
                    Ok(_) => None,
                    Err(e) => {
                        tracing::warn!("[PricingStore] {DOWNLOADED_FILE} 损坏，忽略下载层: {e}");
                        None
                    }
                },
            );

        let meta = std::fs::read_to_string(data_dir.join(META_FILE))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            layers: RwLock::new(Layers::rebuild(custom, downloaded)),
            meta: RwLock::new(meta),
            loaded_fingerprint: RwLock::new(Some(Self::current_fingerprint(data_dir))),
        })
    }

    /// 当前层文件指纹（custom/downloaded 的 mtime；缺文件 = None）。
    fn current_fingerprint(
        data_dir: &Path,
    ) -> (Option<std::time::SystemTime>, Option<std::time::SystemTime>) {
        let mtime = |name: &str| {
            std::fs::metadata(data_dir.join(name))
                .ok()
                .and_then(|m| m.modified().ok())
        };
        (mtime(CUSTOM_FILE), mtime(DOWNLOADED_FILE))
    }

    /// 指纹变化则从盘整体重载（层文件是外部写者可改的真相源；解析失败
    /// 按层降级，与 [`Self::open`] 同语义）。重载是整体重建——条目量级
    /// 千级，重建廉价。
    fn reload_if_changed(&self) {
        let fp = Self::current_fingerprint(&self.data_dir);
        let changed = {
            let guard = match self.loaded_fingerprint.read() {
                Ok(g) => g,
                Err(_) => return,
            };
            *guard != Some(fp)
        };
        if !changed {
            return;
        }
        let custom = std::fs::read_to_string(self.data_dir.join(CUSTOM_FILE))
            .ok()
            .and_then(
                |raw| match serde_json::from_str::<Vec<ModelPricing>>(&raw) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        tracing::warn!("[PricingStore] {CUSTOM_FILE} 损坏，忽略自定义层: {e}");
                        None
                    }
                },
            )
            .unwrap_or_default();
        let downloaded = std::fs::read_to_string(self.data_dir.join(DOWNLOADED_FILE))
            .ok()
            .and_then(
                |raw| match serde_json::from_str::<Vec<ModelPricing>>(&raw) {
                    Ok(v) if !v.is_empty() => Some(v),
                    Ok(_) => None,
                    Err(e) => {
                        tracing::warn!("[PricingStore] {DOWNLOADED_FILE} 损坏，忽略下载层: {e}");
                        None
                    }
                },
            );
        if let Ok(mut layers) = self.layers.write() {
            *layers = Layers::rebuild(custom, downloaded);
        }
        // meta 文件同源热载（import/update 会改 fetched_at/source_url）。
        if let Ok(mut meta) = self.meta.write() {
            *meta = std::fs::read_to_string(self.data_dir.join(META_FILE))
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
        }
        if let Ok(mut guard) = self.loaded_fingerprint.write() {
            *guard = Some(fp);
        }
    }

    /// 分层查表（查表优先级：自定义 > 下载 > 内置；层内 exact → alias →
    /// 条目裸尾段）。条目侧 bare-suffix 对齐内嵌表的查询侧语义——
    /// 用户按配置名加的自定义条目要能被裸名运行时模型命中
    /// （BUG-20261214-001）。
    pub fn lookup(&self, model: &str) -> Option<ModelPricing> {
        // BUG-20261214-001：读前热载——CLI 独立进程改盘对本实例立即可见。
        self.reload_if_changed();
        let m = model.trim();
        if m.is_empty() {
            return None;
        }
        let bare = m.rsplit('/').next().unwrap_or(m);
        let layers = self.layers.read().map_err(|e| e.to_string()).ok()?;
        // 自定义层。
        for key in [m, bare] {
            if let Some(&i) = layers.custom_idx.get(key) {
                return Some(layers.custom[i].clone());
            }
            if let Some(&i) = layers.custom_alias_idx.get(key) {
                return Some(layers.custom[i].clone());
            }
        }
        if let Some(&i) = layers.custom_bare_idx.get(m) {
            return Some(layers.custom[i].clone());
        }
        if m != bare
            && let Some(&i) = layers.custom_bare_idx.get(bare)
        {
            return Some(layers.custom[i].clone());
        }
        // 下载层。
        for key in [m, bare] {
            if let Some(&i) = layers.downloaded_idx.get(key)
                && let Some(entries) = &layers.downloaded
            {
                return Some(entries[i].clone());
            }
        }
        if let Some(&i) = layers.downloaded_bare_idx.get(m)
            && let Some(entries) = &layers.downloaded
        {
            return Some(entries[i].clone());
        }
        if m != bare
            && let Some(&i) = layers.downloaded_bare_idx.get(bare)
            && let Some(entries) = &layers.downloaded
        {
            return Some(entries[i].clone());
        }
        // 内置层（兜底，永在）。
        PricingTable::embedded().lookup(m).cloned()
    }

    /// 分层计价（[`crate::compute_cost_usd`] 的分层版）。查不到 → 0.0。
    pub fn compute_cost_usd(
        &self,
        model: &str,
        input_tokens: i64,
        output_tokens: i64,
        cache_creation_tokens: i64,
        cache_read_tokens: i64,
    ) -> f64 {
        match self.lookup(model) {
            Some(p) => crate::cost_from_pricing(
                &p,
                input_tokens,
                output_tokens,
                cache_creation_tokens,
                cache_read_tokens,
            ),
            None => 0.0,
        }
    }

    /// 分层计价的分项版（明细表用）。查不到 → `None`（调用方记
    /// 空 `pricing_model` + 全 0 分项——「未命中」与「命中免费条目」
    /// 在明细行上可区分）。
    pub fn compute_cost_breakdown(
        &self,
        model: &str,
        input_tokens: i64,
        output_tokens: i64,
        cache_creation_tokens: i64,
        cache_read_tokens: i64,
    ) -> Option<crate::CostBreakdown> {
        self.lookup(model).map(|p| {
            crate::cost_breakdown_from_pricing(
                &p,
                input_tokens,
                output_tokens,
                cache_creation_tokens,
                cache_read_tokens,
            )
        })
    }

    /// 用户自定义条目（全量，UI 编辑列表用）。
    pub fn list_custom(&self) -> Vec<ModelPricing> {
        self.reload_if_changed();
        self.layers
            .read()
            .map(|l| l.custom.clone())
            .unwrap_or_default()
    }

    /// 下载表条目（全量，`None` = 尚未下载过）。
    pub fn list_downloaded(&self) -> Option<Vec<ModelPricing>> {
        self.reload_if_changed();
        self.layers.read().ok().and_then(|l| l.downloaded.clone())
    }

    /// 下载元数据快照。
    pub fn meta(&self) -> PricingMeta {
        self.reload_if_changed();
        self.meta.read().map(|m| m.clone()).unwrap_or_default()
    }

    /// 用下载结果整体替换下载层（全量替换——LiteLLM 表有增有删，diff 合并
    /// 反而留死条目）。tmp+rename 原子写；meta 同步更新。
    pub fn replace_downloaded(
        &self,
        entries: Vec<ModelPricing>,
        meta: PricingMeta,
    ) -> Result<(), String> {
        // BUG-20261221-055：写前跨进程热载（BUG-20261221-040 同族收编）——
        // rebuild 保留内存 custom 层，外部直写会被陈旧层顶住且紧随的
        // refresh_fingerprint 钉死指纹，读路径永不自愈。
        self.reload_if_changed();
        write_json_atomic(&self.data_dir.join(DOWNLOADED_FILE), &entries)?;
        write_json_atomic(&self.data_dir.join(META_FILE), &meta)?;

        let mut layers = self.layers.write().map_err(|e| e.to_string())?;
        *layers = Layers::rebuild(std::mem::take(&mut layers.custom), Some(entries));
        *self.meta.write().map_err(|e| e.to_string())? = meta;
        self.refresh_fingerprint();
        Ok(())
    }

    /// 记录一次失败的下载尝试（ETag 保留旧值供下次增量；fetched_at 刷新
    /// 让 UI 能展示「上次尝试时间」）。只写 meta，不动数据层。
    pub fn record_failed_fetch(&self, source_url: &str) -> Result<(), String> {
        let mut meta = self.meta();
        meta.source_url = Some(source_url.to_string());
        meta.fetched_at = Some(chrono::Local::now().timestamp());
        meta.last_attempt_ok = Some(false); // BUG-20261227-070
        write_json_atomic(&self.data_dir.join(META_FILE), &meta)?;
        *self.meta.write().map_err(|e| e.to_string())? = meta;
        self.refresh_fingerprint();
        Ok(())
    }

    /// 新增/更新自定义条目（按 model_id 幂等 upsert）。
    pub fn upsert_custom(&self, entry: ModelPricing) -> Result<(), String> {
        validate_custom_entry(&entry)?;
        // BUG-20261221-040：写路径补跨进程热载——读路径（lookup/list_custom/
        // meta）有 reload_if_changed 指纹热载（BUG-20261214-001），写路径
        // 漏接：gateway 常驻实例内存层陈旧时（CLI 独立进程刚直写
        // pricing_custom.json），本函数以旧快照合并整体覆盖落盘，把外部
        // 刚写的条目静默抹掉，两侧均无告警。写前与读路径同源重载；
        // 自写后 refresh_fingerprint 免自读（下方既有逻辑）。
        self.reload_if_changed();
        let mut layers = self.layers.write().map_err(|e| e.to_string())?;
        // 先从克隆落盘再改内存（对齐 replace_downloaded 的磁盘优先序）：
        // 此前 mem::take 后 `write_json_atomic(...)?` 提前返回——写盘失败
        // （磁盘满/权限/AV 锁）时磁盘旧文件完好、内存自定义层却被清空，
        // pricing 查表静默丢失全部自定义条目直到重启。
        let mut custom = layers.custom.clone();
        match custom.iter_mut().find(|p| p.model_id == entry.model_id) {
            Some(slot) => *slot = entry,
            None => custom.push(entry),
        }
        write_json_atomic(&self.data_dir.join(CUSTOM_FILE), &custom)?;
        *layers = Layers::rebuild(custom, layers.downloaded.take());
        self.refresh_fingerprint();
        Ok(())
    }

    /// 删除自定义条目。返回是否真的删了。
    pub fn remove_custom(&self, model_id: &str) -> Result<bool, String> {
        // BUG-20261221-040：写路径跨进程热载（upsert_custom 同款）——陈旧
        // 内存层删除合并会复活外部刚删掉的条目（把外部删除顶回去）。
        self.reload_if_changed();
        let mut layers = self.layers.write().map_err(|e| e.to_string())?;
        let before = layers.custom.len();
        // 先从克隆落盘再改内存（同 upsert_custom：写盘失败不清内存层）。
        let custom: Vec<ModelPricing> = layers
            .custom
            .iter()
            .filter(|p| p.model_id != model_id)
            .cloned()
            .collect();
        if custom.len() == before {
            // 没删东西：不落盘，内存原样。
            return Ok(false);
        }
        write_json_atomic(&self.data_dir.join(CUSTOM_FILE), &custom)?;
        *layers = Layers::rebuild(custom, layers.downloaded.take());
        self.refresh_fingerprint();
        Ok(true)
    }

    /// 进程内变更后的指纹刷新（自写自知道——免得下一次读路径把自己的
    /// 落盘误判为外部变更再做一次冗余重载）。
    fn refresh_fingerprint(&self) {
        if let Ok(mut guard) = self.loaded_fingerprint.write() {
            *guard = Some(Self::current_fingerprint(&self.data_dir));
        }
    }
}

/// 自定义条目写入门禁（BUG-20261115-020 横向收口）：model_id 非空 +
/// 基础价/阶梯价全部有限且非负。单一真相源——CLI（`model prices add`，
/// 入口另有同口径前置校验）与 WSAPI（`/api/usage/pricing/custom`，此前
/// 只校验 model_id）两个写入口共用此门，绕过入口直调 upsert_custom 的
/// 路径也被拦。负价无合法计费语义（成本是可观测性数据，不存在返佣
/// 结算）；NaN/±inf 手工构造同样拦（JSON 侧越界字面量被 serde_json 整表
/// 拒绝不可达——BUG-20261202-043 勘误；本门护直调路径）。下载层/import
/// **不经此门**（整表
/// 降级对一条畸形价过度）——那侧由计价出口钳
/// （`pricing::clamp_negative_prices`）纵深兜底。
fn validate_custom_entry(entry: &ModelPricing) -> Result<(), String> {
    if entry.model_id.trim().is_empty() {
        return Err("modelId 不能为空".into());
    }
    for (name, v) in [
        ("input", entry.input_cost_per_million),
        ("output", entry.output_cost_per_million),
        ("cache_read", entry.cache_read_cost_per_million),
        ("cache_creation", entry.cache_creation_cost_per_million),
    ] {
        if !v.is_finite() {
            return Err(format!("{name} 价格须为有限数值（拒绝 NaN/±inf）"));
        }
        if v < 0.0 {
            return Err(format!("{name} 价格不能为负（计费域无负单价语义）"));
        }
    }
    if let Some(tiers) = &entry.price_tiers {
        for (i, t) in tiers.iter().enumerate() {
            if t.min_prompt_tokens < 0 {
                return Err(format!("第 {} 条阶梯价阈值不能为负", i + 1));
            }
            for (name, v) in [
                ("input", t.input_cost_per_million),
                ("output", t.output_cost_per_million),
                ("cache_read", t.cache_read_cost_per_million),
                ("cache_creation", t.cache_creation_cost_per_million),
            ] {
                let Some(v) = v else { continue };
                if !v.is_finite() {
                    return Err(format!("第 {} 条阶梯 {name} 价须为有限数值", i + 1));
                }
                if v < 0.0 {
                    return Err(format!("第 {} 条阶梯 {name} 价不能为负", i + 1));
                }
            }
        }
    }
    Ok(())
}

/// 下载层整体替换的条目数闸（BUG-20261118-157）：[`MIN_FILTERED_ENTRIES`]
/// 防劫持阈值此前只在编译期内嵌路径（build.rs）接线——运行时三个替换入口
/// （网络拉取 `pricing_sync` / CLI `model prices import` / Dashboard 离线
/// 导入端点）都只过 `parse_litellm_json` 的 0 条检查，1~99 条的代理劫持
/// 页 / 截断 payload / 传错文件会**静默替换下载层 + 刷写 meta**（etag/
/// entry_count 同盘），违反 MIN_FILTERED_ENTRIES 文档声明的「宁可降级保
/// 旧表」契约。单一真相源——三个入口共用本函数；[`PricingStore::replace_downloaded`]
/// 本体不加闸（数据层原语：分层/合并语义测试用 1-2 条合成表是合法用法，
/// 来源校验是入口职责不是存储职责）。返回收录条目数。
pub fn validate_downloaded_entries(entries: &[ModelPricing]) -> Result<usize, String> {
    let n = entries.len();
    if n < MIN_FILTERED_ENTRIES {
        return Err(format!(
            "价目表条目数过少（{n} < {MIN_FILTERED_ENTRIES}）——疑似代理劫持页/截断 \
             payload/传错文件，保留旧表；少量自定义价请用自定义层（model prices add）"
        ));
    }
    Ok(n)
}

/// 原子写（起委托唯一临时名权威 helper——旧固定 `.json.tmp`
/// 并发互踩 + 先删后 rename 的崩溃窗口一并根除；helper 内部同目录临时文件
/// 保证同分区 rename）。
///
/// 复查追补：本模块不受 `usage-store` 门控（自定义价目层
/// 恒编译），而 `nemesis-utils` 只是 `usage-store` 的 optional dep（
/// 关账本时 rusqlite/nemesis-utils/守卫模块一并退出依赖图）——
/// a188d09a 引入的无门引用让 `cargo check -p nemesis-data
/// --no-default-features` 等 IoT 裁剪形态编译破裂（nemesis_utils，
/// 全 workspace 构建因 feature 归一恒真被掩盖）。补门控：有 utils 走权威
/// helper；无 utils 走下方同语义 fallback（非第二权威——有 utils 的构建
/// 恒走 utils 版）。
#[cfg(feature = "usage-store")]
fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(value).map_err(|e| format!("serialize: {e}"))?;
    nemesis_utils::file::write_file_atomic(&path.to_string_lossy(), raw.as_bytes(), 0o644)
        .map_err(|e| format!("atomic write {}: {e}", path.display()))
}

/// 无 `nemesis-utils` 形态（usage-store 关，IoT 裁剪）的同语义原子写：
/// 同目录 pid+序数+纳秒临时名 create_new → 写+flush+sync → rename 覆盖
/// → 失败清理临时文件——镜像权威 helper
/// （`nemesis_utils::file::write_file_atomic`）的语义，仅在 utils 缺席的
/// 构建参与编译。
#[cfg(not(feature = "usage-store"))]
fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    use std::fs;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    let raw = serde_json::to_string_pretty(value).map_err(|e| format!("serialize: {e}"))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("atomic write {}: mkdir: {e}", path.display()))?;

    // 同权威 helper 的唯一性方案：时间戳不唯一（Windows 粗粒度刷新），
    // 叠加进程级单调序数；跨进程由 pid 承担（低频配置写场景）。
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp_path = parent.join(format!(
        ".tmp-{}-{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let mut created = false;
    let result = (|| -> Result<(), String> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o644);
        }
        let mut tmp = opts
            .open(&tmp_path)
            .map_err(|e| format!("atomic write {}: create temp: {e}", path.display()))?;
        created = true;
        tmp.write_all(raw.as_bytes())
            .map_err(|e| format!("atomic write {}: write temp: {e}", path.display()))?;
        tmp.flush()
            .map_err(|e| format!("atomic write {}: flush: {e}", path.display()))?;
        tmp.sync_all()
            .map_err(|e| format!("atomic write {}: sync: {e}", path.display()))?;
        drop(tmp);
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("atomic write {}: rename: {e}", path.display()))?;
        Ok(())
    })();

    if result.is_err() && created {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests;

// 覆盖率补充测试（分层 alias 索引 / 损坏降级 / 下载层装载）。
#[cfg(test)]
mod cov_tests;

// Wave6B 覆盖率收尾：见 cov_wave6b_tests.rs 头注释。
#[cfg(test)]
mod cov_wave6b_tests;
