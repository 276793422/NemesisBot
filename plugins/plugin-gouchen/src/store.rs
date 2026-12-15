//! 存储层——议题/扫描/研判/缓存/用量五类落盘（P1 本机 attack 面）。
//!
//! 数据树（`<plugin_data>/attack/`）：
//! - `scans/<scan_id>.json`——扫描运行元数据（ScanRun）；
//! - `issues/<issue_id>.json`——议题一文件，内存索引装载期重建
//!   （幂等键 `path\u{1}md5\u{1}rule` → issue_id）；
//! - `analysis/<issue_id>.json`——研判结论追加（最新在前）；
//! - `cache/conclusions.json`——结论缓存单文件（内容级，按 rules_fp 失效；
//!   **写透**——急停/崩溃中断后缓存仍有产物价值）；
//! - `cache/usage_daily.json`——日程 token 用量账本（保险丝账面）；
//! - `targets.json`——目标注册表（批次二——随数据集换代）；
//! - `dataset.json`——数据集状态与动作史（批次二 D5）；
//! - `events.jsonl`——关键事件追加文件（2000 行轮转留一代 `events.1.jsonl`）。
//!
//! 归档区 `<plugin_data>/archives/<unix_ms>/`：attack 树**外**，开赛初始化时
//! 整树 rename 的落点（树外才能原子完成）；不参与 TTL。
//!
//! 诚实性分层（派生数据与工作产物不同命）：议题/扫描/研判是**工作产物**
//! ——解析失败 fail-loud 不吞（丢结论=丢操作员的研判史）；缓存/用量是
//! **派生数据**——损坏诚实注记后重建（零工作损失，重建成本一次重研判）。
//!
//! 写透次序同理分两档：**权威状态**（议题/目标注册表/数据集）写透先行——
//! 盘上落定才提交内存副本，写盘失败时内存不领先盘上、失败的操作重试不被
//! 内存半成品挡路；**派生数据**（缓存/用量）内存先行——用量记的是「已经
//! 花掉的 token」，写盘失败也必须计入熔断账面。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

use crate::model::{
    AnalysisFile, AnalysisRecord, CacheEntry, CacheIndex, Issue, SCHEMA_VERSION, ScanRun, UsageDay,
    UsageLedger, scan_status,
};
use crate::timeutil::utc_date_key;

// ---------------------------------------------------------------------------
// 路径布局
// ---------------------------------------------------------------------------

/// id → 目录内文件路径单点闸（BUG-20261214-015：caller id（工具入参回传
/// 的句柄）与自铸 id 一律先过 `model::check_id` 再 join——路径穿越/绝对
/// 路径 join 在这里统一死掉，store 层各存取函数不再各自裸拼）。
pub(crate) fn id_path(dir: &Path, id: &str, suffix: &str, what: &str) -> Result<PathBuf, String> {
    crate::model::check_id(id, what)?;
    Ok(dir.join(format!("{id}{suffix}")))
}

/// 数据树路径集（engine 与 store 共用的单一布局真相源）。
#[derive(Debug, Clone)]
pub struct StorePaths {
    /// `<plugin_data>`（插件数据根——归档区在 attack 树外，整树 rename
    /// 归档才能原子完成，D5）。
    pub data_root: PathBuf,
    /// `<plugin_data>/attack`（分面树的 attack 臂）。
    pub attack_dir: PathBuf,
}

impl StorePaths {
    pub fn new(plugin_data_dir: &Path) -> Self {
        Self {
            data_root: plugin_data_dir.to_path_buf(),
            attack_dir: plugin_data_dir.join("attack"),
        }
    }

    pub fn scans_dir(&self) -> PathBuf {
        self.attack_dir.join("scans")
    }

    pub fn issues_dir(&self) -> PathBuf {
        self.attack_dir.join("issues")
    }

    pub fn analysis_dir(&self) -> PathBuf {
        self.attack_dir.join("analysis")
    }

    pub fn cache_file(&self) -> PathBuf {
        self.attack_dir.join("cache").join("conclusions.json")
    }

    pub fn usage_file(&self) -> PathBuf {
        self.attack_dir.join("cache").join("usage_daily.json")
    }

    /// 目标注册表（数据集内隔离——随 attack 树生灭）。
    pub fn targets_file(&self) -> PathBuf {
        self.attack_dir.join("targets.json")
    }

    /// 数据集状态。
    pub fn dataset_file(&self) -> PathBuf {
        self.attack_dir.join("dataset.json")
    }

    /// 侦察快照目录（批次 B——快照自包含 JSON，随 attack 树归档）。
    pub fn recons_dir(&self) -> PathBuf {
        self.attack_dir.join("recons")
    }

    /// 服务面探测目录（批次 B——`<target_id>.json` 最新 + `<target_id>.
    /// history.jsonl` 史册）。
    pub fn probes_dir(&self) -> PathBuf {
        self.attack_dir.join("probes")
    }

    /// 入口/后门目录（批次 C——一入口一文件）。
    pub fn entries_dir(&self) -> PathBuf {
        self.attack_dir.join("entries")
    }

    /// 动作运行史（`<attack>/action_runs/<run_id>.json`——act_run 落档面）。
    pub fn action_runs_dir(&self) -> PathBuf {
        self.attack_dir.join("action_runs")
    }

    /// 流水线运行实例（`<attack>/pipe_runs/<run_id>.json`——pipe_run 落档
    /// 面，每步完成写透：运行中可读进度）。
    pub fn pipe_runs_dir(&self) -> PathBuf {
        self.attack_dir.join("pipe_runs")
    }

    /// 缴获目录（批次 C——元数据 + 内容旁车同树平文件）。
    pub fn captures_dir(&self) -> PathBuf {
        self.attack_dir.join("captures")
    }

    /// 诊断档目录（批次五 B——一次诊断一文件，失败流水线巡检落档面）。
    pub fn diagnostics_dir(&self) -> PathBuf {
        self.attack_dir.join("diagnostics")
    }

    /// 战报导出根（批次五 C——`<plugin_data>/dossiers/<ts>_<标签>/`；
    /// attack 树外——导出是赛后动作，不随数据集手术）。
    pub fn dossiers_dir(&self) -> PathBuf {
        self.data_root.join("dossiers")
    }

    /// 得分物目录（批次 D——一 flag 一文件）。
    pub fn flags_dir(&self) -> PathBuf {
        self.attack_dir.join("flags")
    }

    /// 提交通道配置（批次 D——单例文件，随数据集归档）。
    pub fn channel_file(&self) -> PathBuf {
        self.attack_dir.join("channel.json")
    }

    /// 关键事件追加文件（D2——gateway 通用桥 tail 消费）。
    pub fn events_file(&self) -> PathBuf {
        self.attack_dir.join("events.jsonl")
    }

    /// 事件轮转留一代（2000 行帽）。
    pub fn events_rotated_file(&self) -> PathBuf {
        self.attack_dir.join("events.1.jsonl")
    }

    /// 归档区（`<plugin_data>/archives/<stamp>`——attack 树外，整树
    /// rename 落点；不参与 TTL）。
    pub fn archives_dir(&self) -> PathBuf {
        self.data_root.join("archives")
    }

    /// 载荷库根（批次 D——data_root 层：操作机工具料，随数据集归档不删）。
    pub fn payloads_dir(&self) -> PathBuf {
        self.data_root.join("payloads")
    }

    /// 内容寻址 blob 目录（payloads/blobs/<sha256>）。
    pub fn payload_blobs_dir(&self) -> PathBuf {
        self.payloads_dir().join("blobs")
    }

    /// blob 文件（sha256 hex64 为文件名——路径穿越不可行：调用方先过 hex 闸）。
    pub fn payload_blob_file(&self, sha256: &str) -> PathBuf {
        self.payload_blobs_dir().join(sha256)
    }

    /// 脚本执行临时目录（script 步/script_run blob 落点，跑完即清）。
    pub fn payload_tmp_dir(&self) -> PathBuf {
        self.payloads_dir().join("tmp")
    }

    /// 载荷清单文件（payloads/manifest.json）。
    pub fn payload_manifest_file(&self) -> PathBuf {
        self.payloads_dir().join("manifest.json")
    }

    /// 分发服务状态文件（data_root/payload_server.json——重启恢复上次启停态）。
    pub fn payload_server_file(&self) -> PathBuf {
        self.data_root.join("payload_server.json")
    }

    /// 回连监听状态文件（data_root/cshell.json——重启恢复上次启停态）。
    pub fn cshell_server_file(&self) -> PathBuf {
        self.data_root.join("cshell.json")
    }

    /// 防守翼存储根（data_root 层——防守语料与操作机现场伴生，随数据集
    /// 归档不删，与 payloads 同层；批次四 A）。
    pub fn defense_dir(&self) -> PathBuf {
        self.data_root.join("defense")
    }

    /// 文件监控目录（defense/monitor）。
    pub fn defense_monitor_dir(&self) -> PathBuf {
        self.defense_dir().join("monitor")
    }

    /// 监控基线（defense/monitor/baseline.json——同根重采覆盖）。
    pub fn defense_baseline_file(&self) -> PathBuf {
        self.defense_monitor_dir().join("baseline.json")
    }

    /// 变化史追加文件（defense/monitor/changes.jsonl——轮转留一代）。
    pub fn defense_changes_file(&self) -> PathBuf {
        self.defense_monitor_dir().join("changes.jsonl")
    }

    /// 变化史轮转留一代。
    pub fn defense_changes_rotated_file(&self) -> PathBuf {
        self.defense_monitor_dir().join("changes.1.jsonl")
    }

    /// 自动巡逻欲态（defense/monitor/watch.json——重启恢复）。
    pub fn defense_watch_file(&self) -> PathBuf {
        self.defense_monitor_dir().join("watch.json")
    }

    /// 备份库根（defense/backups/<条目哈希>/<版本毫秒>）。
    pub fn defense_backups_dir(&self) -> PathBuf {
        self.defense_dir().join("backups")
    }

    /// 备份轮转策略（defense/backups/policy.json）。
    pub fn defense_backup_policy_file(&self) -> PathBuf {
        self.defense_backups_dir().join("policy.json")
    }

    /// 日志监听欲态（defense/logtail.json——重启恢复；批次四 B）。
    pub fn defense_logtail_file(&self) -> PathBuf {
        self.defense_dir().join("logtail.json")
    }

    /// 日志收割行（defense/logtail.jsonl——轮转留一代）。
    pub fn defense_log_events_file(&self) -> PathBuf {
        self.defense_dir().join("logtail.jsonl")
    }

    /// 日志收割行轮转留一代。
    pub fn defense_log_events_rotated_file(&self) -> PathBuf {
        self.defense_dir().join("logtail.1.jsonl")
    }

    /// 流量 tap 欲态（defense/tap.json——重启恢复）。
    pub fn defense_tap_state_file(&self) -> PathBuf {
        self.defense_dir().join("tap.json")
    }

    /// 流量摘要行（defense/tapd.jsonl——轮转留一代）。
    pub fn defense_tap_events_file(&self) -> PathBuf {
        self.defense_dir().join("tapd.jsonl")
    }

    /// 流量摘要行轮转留一代。
    pub fn defense_tap_events_rotated_file(&self) -> PathBuf {
        self.defense_dir().join("tapd.1.jsonl")
    }

    /// 外流告警欲态（defense/exfil.json——D9 形态规则真相源）。
    pub fn defense_exfil_file(&self) -> PathBuf {
        self.defense_dir().join("exfil.json")
    }

    /// 外流告警台账（defense/exfil.jsonl——轮转留一代）。
    pub fn defense_exfil_events_file(&self) -> PathBuf {
        self.defense_dir().join("exfil.jsonl")
    }

    pub fn defense_exfil_events_rotated_file(&self) -> PathBuf {
        self.defense_dir().join("exfil.1.jsonl")
    }

    /// 跨面升格台账（defense/promote.jsonl——轮转留一代；审计面）。
    pub fn defense_promote_events_file(&self) -> PathBuf {
        self.defense_dir().join("promote.jsonl")
    }

    pub fn defense_promote_events_rotated_file(&self) -> PathBuf {
        self.defense_dir().join("promote.1.jsonl")
    }

    /// 挂起清单（defense/suspends.json——维护模式持久化；重启恢复 + 到期
    /// 自动恢复调度扫描）。
    pub fn defense_suspends_file(&self) -> PathBuf {
        self.defense_dir().join("suspends.json")
    }

    /// 哨兵台账（defense/assets.json——记录件注册表；重启恢复 + 自愈依据）。
    pub fn defense_assets_file(&self) -> PathBuf {
        self.defense_dir().join("assets.json")
    }

    /// 建全目录树（幂等）。
    pub fn ensure(&self) -> Result<(), String> {
        for d in [
            self.attack_dir.clone(),
            self.scans_dir(),
            self.issues_dir(),
            self.analysis_dir(),
            self.attack_dir.join("cache"),
            self.recons_dir(),
            self.probes_dir(),
            self.entries_dir(),
            self.action_runs_dir(),
            self.pipe_runs_dir(),
            self.diagnostics_dir(),
            self.captures_dir(),
            self.flags_dir(),
            self.defense_monitor_dir(),
            self.defense_backups_dir(),
            self.defense_dir(),
        ] {
            std::fs::create_dir_all(&d)
                .map_err(|e| format!("数据目录创建失败 {}: {e}", d.display()))?;
        }
        Ok(())
    }
}

pub(crate) fn write_json_pretty<T: serde::Serialize>(path: &Path, v: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(v).map_err(|e| format!("序列化失败: {e}"))?;
    // 原子落盘：先写同目录临时文件再改名就位。运行实例走「每步写透」语义，
    // 轮询读者与写者并发是常态——就地截断写会被读者撞见半截 JSON
    // （EOF/trailing characters 撕裂读）；改名后读者只见完整旧文件或完整新文件。
    // 清单按 .json 后缀过滤，残留 .tmp 不入册。改名撞瞬时句柄（AV/并发读者）
    // 退避重试三次，仍败则清理临时文件并诚实报错。
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &s).map_err(|e| format!("写盘失败 {}: {e}", tmp.display()))?;
    let mut last_err = None;
    for _ in 0..3 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!(
        "落盘失败 {}: {:?}",
        path.display(),
        last_err.map(|e| e.to_string())
    ))
}

pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, String> {
    serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("JSON 解析失败: {e}"))
}

// ---------------------------------------------------------------------------
// 议题存储
// ---------------------------------------------------------------------------

/// upsert 结果（action 面统计与诚实计数消费）。
#[derive(Debug, Clone, PartialEq)]
pub enum UpsertOutcome {
    /// 新立议题。
    Created(String),
    /// 重复命中——既有议题更新（hit_count 递增；status/feedback 不动）。
    Updated { issue_id: String, hit_count: u64 },
}

/// 议题存储：内存权威副本 + 每议题一文件写透 + 幂等索引。
pub struct IssueStore {
    dir: PathBuf,
    /// issue_id → 议题（内存权威副本；引擎单写者纪律下与盘上同步）。
    issues: BTreeMap<String, Issue>,
    /// 幂等键 → issue_id（装载期重建）。
    index: HashMap<String, String>,
    /// 装载期破损文件清单（路径+拒因——诚实注记消费，不静默丢）。
    pub corrupt: Vec<String>,
}

impl IssueStore {
    /// 装载：枚举 issues/ 全部 *.json 重建索引与副本。破损文件进 corrupt
    /// 清单（工作产物不静默丢，也不让单文件毁掉整个装载）。
    pub fn load(dir: &Path) -> Self {
        let mut store = Self {
            dir: dir.to_path_buf(),
            issues: BTreeMap::new(),
            index: HashMap::new(),
            corrupt: Vec::new(),
        };
        let Ok(rd) = std::fs::read_dir(dir) else {
            return store; // 目录缺席 = 首跑，空库
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort(); // 破损清单顺序确定化（跨平台一致）
        for n in names {
            let path = dir.join(&n);
            let raw = match std::fs::read_to_string(&path) {
                Ok(r) => r,
                Err(e) => {
                    store.corrupt.push(format!("issues/{n}: 读取失败 {e}"));
                    continue;
                }
            };
            match parse_json::<Issue>(&raw) {
                Ok(issue) => {
                    let key = crate::model::issue_key(
                        &issue.face,
                        &issue.source,
                        &issue.path,
                        &issue.content_md5,
                        &issue.rule_id,
                    );
                    if store.index.contains_key(&key) {
                        store.corrupt.push(format!(
                            "issues/{n}: 幂等键撞车（issue_id {}）",
                            issue.issue_id
                        ));
                        continue;
                    }
                    store.index.insert(key, issue.issue_id.clone());
                    store.issues.insert(issue.issue_id.clone(), issue);
                }
                Err(e) => store.corrupt.push(format!("issues/{n}: {e}")),
            }
        }
        store
    }

    /// 幂等 upsert：新命中立议题；同键重复命中更新既有议题
    /// （hit_count+1 / last_scan_id / updated_ms；**status 与 feedback 不动**
    /// ——扫描不推翻操作员的最终动作）。落盘失败返回 Err（调用方记 notes）。
    pub fn upsert(
        &mut self,
        target_id: &str,
        path: &str,
        rule_id: &str,
        layer: &str,
        content_md5: &str,
        scan_id: &str,
    ) -> Result<UpsertOutcome, String> {
        let key = crate::model::issue_key(
            crate::model::face::ATTACK,
            crate::model::issue_source::ATTACK,
            path,
            content_md5,
            rule_id,
        );
        if let Some(issue_id) = self.index.get(&key).cloned() {
            let issue = self
                .issues
                .get_mut(&issue_id)
                .ok_or_else(|| format!("索引指向缺失议题 {issue_id}（内存不一致）"))?;
            // 写透先行：盘上落定才提交内存副本（重中的 updated_ms 是 TTL
            // 年龄锚——写盘失败却只在内存里刷新，会让内存年龄与盘上分叉）。
            let mut next = issue.clone();
            next.hit_count += 1;
            next.last_scan_id = scan_id.to_string();
            next.updated_ms = crate::timeutil::now_ms();
            write_json_pretty(&id_path(&self.dir, &issue_id, ".json", "议题")?, &next)?;
            let hit_count = next.hit_count;
            *issue = next;
            return Ok(UpsertOutcome::Updated {
                issue_id,
                hit_count,
            });
        }
        let issue = Issue::new(target_id, path, rule_id, layer, content_md5, scan_id);
        write_json_pretty(
            &id_path(&self.dir, &issue.issue_id, ".json", "议题")?,
            &issue,
        )?;
        self.index.insert(key, issue.issue_id.clone());
        self.issues.insert(issue.issue_id.clone(), issue.clone());
        Ok(UpsertOutcome::Created(issue.issue_id))
    }

    /// 防守语料 upsert（D2——face=defense + source 标签；幂等键带语料面，
    /// 与攻击扫描同文件同规则互不吞并；target_id 恒本机）。语义与 upsert
    /// 同构：新命中立议题 / 重复命中更新（hit_count+1，status/feedback 不动）。
    pub fn upsert_defense(
        &mut self,
        source: &str,
        rule_id: &str,
        layer: &str,
        path: &str,
        content_md5: &str,
        ref_id: &str,
    ) -> Result<UpsertOutcome, String> {
        let key = crate::model::issue_key(
            crate::model::face::DEFENSE,
            source,
            path,
            content_md5,
            rule_id,
        );
        if let Some(issue_id) = self.index.get(&key).cloned() {
            let issue = self
                .issues
                .get_mut(&issue_id)
                .ok_or_else(|| format!("索引指向缺失议题 {issue_id}（内存不一致）"))?;
            let mut next = issue.clone();
            next.hit_count += 1;
            next.last_scan_id = ref_id.to_string();
            next.updated_ms = crate::timeutil::now_ms();
            write_json_pretty(&id_path(&self.dir, &issue_id, ".json", "议题")?, &next)?;
            let hit_count = next.hit_count;
            *issue = next;
            return Ok(UpsertOutcome::Updated {
                issue_id,
                hit_count,
            });
        }
        let issue = Issue::defense(source, rule_id, layer, path, content_md5, ref_id);
        write_json_pretty(
            &id_path(&self.dir, &issue.issue_id, ".json", "议题")?,
            &issue,
        )?;
        self.index.insert(key, issue.issue_id.clone());
        self.issues.insert(issue.issue_id.clone(), issue.clone());
        Ok(UpsertOutcome::Created(issue.issue_id))
    }

    /// 按 id 取议题。
    pub fn get(&self, issue_id: &str) -> Option<&Issue> {
        self.issues.get(issue_id)
    }

    /// 全量副本（列表动作遍历用；BTreeMap 保 id 有序）。
    pub fn all(&self) -> Vec<&Issue> {
        self.issues.values().collect()
    }

    /// 覆写议题（feedback / rejudge 状态转移的持久化路径）。
    pub fn persist(&self, issue: &Issue) -> Result<(), String> {
        write_json_pretty(
            &id_path(&self.dir, &issue.issue_id, ".json", "议题")?,
            issue,
        )
    }

    /// 内存副本更新 + 持久化（替换语义：调用方改完 clone 传回）。
    pub fn replace(&mut self, issue: Issue) -> Result<(), String> {
        self.persist(&issue)?;
        self.issues.insert(issue.issue_id.clone(), issue);
        Ok(())
    }

    /// TTL 回收（批次二）：updated_ms 早于 cutoff 的议题整体出册（内存 +
    /// 盘上文件同删；幂等键索引同步摘除）。返回 `(已出册 issue_id 清单,
    /// 失败明细)`——**部分失败不吞成功部分**：回收成功的议题由调用方
    /// 连带删研判史（否则研判文件成永久孤儿）；删除失败的议题留册（内存
    /// 副本不出——不落内存删盘上留的幽灵态）待下轮 sweep 重试，明细进
    /// 第二元。
    pub fn remove_older_than(&mut self, cutoff_ms: u64) -> (Vec<String>, Vec<String>) {
        let stale: Vec<String> = self
            .issues
            .values()
            .filter(|i| i.updated_ms < cutoff_ms)
            .map(|i| i.issue_id.clone())
            .collect();
        let mut removed = Vec::new();
        let mut errs = Vec::new();
        for id in stale {
            let path = match id_path(&self.dir, &id, ".json", "议题") {
                Ok(p) => p,
                Err(e) => {
                    errs.push(e);
                    continue;
                }
            };
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    errs.push(format!("issues/{id}: {e}"));
                    continue;
                }
            }
            if let Some(i) = self.issues.remove(&id) {
                self.index.remove(&crate::model::issue_key(
                    &i.face,
                    &i.source,
                    &i.path,
                    &i.content_md5,
                    &i.rule_id,
                ));
            }
            removed.push(id);
        }
        (removed, errs)
    }
}

// ---------------------------------------------------------------------------
// 扫描存储
// ---------------------------------------------------------------------------

/// 扫描运行存储（每运行一文件；装载 sweep 消费）。
pub struct ScanStore {
    dir: PathBuf,
}

impl ScanStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    pub fn save(&self, run: &ScanRun) -> Result<(), String> {
        write_json_pretty(&id_path(&self.dir, &run.scan_id, ".json", "扫描")?, run)
    }

    /// 装载全部扫描记录（按 started_ms 升序——列表动作倒序投影）。
    /// 破损记录 fail-loud（扫描史是工作产物）。
    pub fn load_all(&self) -> Result<Vec<ScanRun>, String> {
        let mut runs = Vec::new();
        if !self.dir.exists() {
            return Ok(runs);
        }
        let rd = std::fs::read_dir(&self.dir)
            .map_err(|e| format!("扫描目录读取失败 {}: {e}", self.dir.display()))?;
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let raw = std::fs::read_to_string(self.dir.join(&n))
                .map_err(|e| format!("扫描记录 {n} 读取失败: {e}"))?;
            runs.push(parse_json::<ScanRun>(&raw).map_err(|e| format!("扫描记录 {n}: {e}"))?);
        }
        runs.sort_by_key(|r| r.started_ms);
        Ok(runs)
    }

    /// 中断 sweep：仍在 running 的记录补记 interrupted（重启前残留——
    /// 扫描线程已死，运行态是谎话）。返回补记条数。
    pub fn sweep_interrupted(&self) -> Result<usize, String> {
        let mut n = 0;
        for mut run in self.load_all()? {
            if run.status == scan_status::RUNNING {
                run.status = scan_status::INTERRUPTED.to_string();
                run.finished_ms = Some(crate::timeutil::now_ms());
                run.notes
                    .push("装载 sweep：进程重启前残留 running 态，补记中断".to_string());
                self.save(&run)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// TTL 回收（批次二）：年龄锚 = finished_ms（缺席回落 started_ms）。
    /// 返回 `(已删条数, 失败明细)`——删除失败的记录留盘下轮重试；成功条目
    /// 照常计数（部分失败不吞成功部分，与议题回收同契约）。
    pub fn remove_older_than(&self, cutoff_ms: u64) -> Result<(usize, Vec<String>), String> {
        let mut removed = 0usize;
        let mut errs = Vec::new();
        for run in self.load_all()? {
            let anchor = run.finished_ms.unwrap_or(run.started_ms);
            if anchor >= cutoff_ms {
                continue;
            }
            let path = match id_path(&self.dir, &run.scan_id, ".json", "扫描") {
                Ok(p) => p,
                Err(e) => {
                    errs.push(e);
                    continue;
                }
            };
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                // 文件已不在 = 目标态达成（幂等成功，计数——它确实回收了）。
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => removed += 1,
                Err(e) => errs.push(format!("scans/{}: {e}", run.scan_id)),
            }
        }
        Ok((removed, errs))
    }
}

// ---------------------------------------------------------------------------
// 研判存储
// ---------------------------------------------------------------------------

/// 研判结论存储（每议题一文件，conclusions 最新在前——重研判不抹史）。
pub struct AnalysisStore {
    dir: PathBuf,
}

impl AnalysisStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    /// 追加一条结论（读改写；文件缺席 = 建档首录）。
    /// 破损既有文件 fail-loud（研判史是工作产物，不静默重建）。
    pub fn append(&self, issue: &Issue, rec: AnalysisRecord) -> Result<(), String> {
        let path = id_path(&self.dir, &issue.issue_id, ".json", "研判")?;
        let mut file = if path.exists() {
            let raw = std::fs::read_to_string(&path)
                .map_err(|e| format!("研判文件读取失败 {}: {e}", path.display()))?;
            let mut f: AnalysisFile = parse_json(&raw)
                .map_err(|e| format!("研判文件破损 {}: {e}（需人工修复）", path.display()))?;
            f.conclusions.insert(0, rec); // 最新在前
            f
        } else {
            AnalysisFile {
                schema_version: SCHEMA_VERSION,
                issue_id: issue.issue_id.clone(),
                face: issue.face.clone(),
                direction: issue.direction.clone(),
                target_id: issue.target_id.clone(),
                conclusions: vec![rec],
            }
        };
        // 结论数帽（防无限追加胀盘——保留最新 20 条足够审计回溯）。
        file.conclusions.truncate(20);
        write_json_pretty(&path, &file)
    }

    /// 读单议题研判文件（None = 尚无结论）。
    pub fn load(&self, issue_id: &str) -> Result<Option<AnalysisFile>, String> {
        let path = id_path(&self.dir, issue_id, ".json", "研判")?;
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("研判文件读取失败 {}: {e}", path.display()))?;
        parse_json(&raw).map(Some)
    }

    /// 最新结论（None = 尚无）。
    pub fn latest(&self, issue_id: &str) -> Result<Option<AnalysisRecord>, String> {
        Ok(self
            .load(issue_id)?
            .and_then(|f| f.conclusions.into_iter().next()))
    }

    /// 删除单议题研判文件（TTL 连带回收——议题出册后研判史随行）。
    /// 文件缺席 = 幂等成功。
    pub fn remove_issue(&self, issue_id: &str) -> Result<(), String> {
        let path = id_path(&self.dir, issue_id, ".json", "研判")?;
        if !path.exists() {
            return Ok(());
        }
        std::fs::remove_file(&path).map_err(|e| format!("研判文件删除失败 {}: {e}", path.display()))
    }
}

// ---------------------------------------------------------------------------
// 结论缓存（派生数据——损坏诚实注记重建）
// ---------------------------------------------------------------------------

/// 结论缓存（单文件写透；键 = 内容 MD5，命中要求 rules_fp 一致）。
pub struct CacheStore {
    path: PathBuf,
    index: CacheIndex,
}

impl CacheStore {
    /// 装载。返回 (store, 诚实注记)——派生数据损坏 = 注记后重建（不炸）。
    pub fn load(path: &Path) -> (Self, Option<String>) {
        if let Ok(raw) = std::fs::read_to_string(path) {
            match parse_json::<CacheIndex>(&raw) {
                Ok(idx) => {
                    return (
                        Self {
                            path: path.to_path_buf(),
                            index: idx,
                        },
                        None,
                    );
                }
                Err(e) => {
                    let note = format!("结论缓存损坏（派生数据，注记后重建）: {e}");
                    let store = Self {
                        path: path.to_path_buf(),
                        index: CacheIndex::default(),
                    };
                    return (store, Some(note));
                }
            }
        }
        (
            Self {
                path: path.to_path_buf(),
                index: CacheIndex::default(),
            },
            None,
        )
    }

    /// 查缓存（md5 + 规则集指纹双键一致才命中——规则改版自动失效）。
    pub fn get(&self, md5: &str, rules_fp: &str) -> Option<&CacheEntry> {
        self.index
            .entries
            .get(md5)
            .filter(|e| e.rules_fp == rules_fp)
    }

    /// 写缓存（写透——急停/崩溃中断后已有结论不丢）。
    pub fn put(&mut self, md5: &str, entry: CacheEntry) -> Result<(), String> {
        self.index.entries.insert(md5.to_string(), entry);
        write_json_pretty(&self.path, &self.index)
    }

    /// 剪枝：丢弃当前指纹之外的陈旧条目（换规则后瘦身；返回清理条数）
    /// ——批次二启动清扫接线消费（P1 指纹失效走查询侧自然过期）。
    #[allow(dead_code)]
    pub fn prune_except(&mut self, rules_fp: &str) -> Result<usize, String> {
        let before = self.index.entries.len();
        self.index.entries.retain(|_, e| e.rules_fp == rules_fp);
        let removed = before - self.index.entries.len();
        if removed > 0 {
            write_json_pretty(&self.path, &self.index)?;
        }
        Ok(removed)
    }

    /// 失效单条（issue_rejudge 前置——强制下轮真研判；返回是否真有条目被删）。
    pub fn remove(&mut self, md5: &str) -> Result<bool, String> {
        if self.index.entries.remove(md5).is_some() {
            write_json_pretty(&self.path, &self.index)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// 条目总数（观测面）。
    pub fn total_entries(&self) -> usize {
        self.index.entries.len()
    }

    /// TTL 回收（批次二）：meta.at_ms 早于 cutoff 的条目清除（派生数据
    /// ——结论可重研判再生，回收零工作损失）。有清除才写透。返回条数。
    pub fn remove_older_than(&mut self, cutoff_ms: u64) -> Result<usize, String> {
        let before = self.index.entries.len();
        self.index.entries.retain(|_, e| e.meta.at_ms >= cutoff_ms);
        let removed = before - self.index.entries.len();
        if removed > 0 {
            write_json_pretty(&self.path, &self.index)?;
        }
        Ok(removed)
    }
}

// ---------------------------------------------------------------------------
// 用量账本（派生数据——损坏诚实注记重建）
// ---------------------------------------------------------------------------

/// 日程 token 用量账本（保险丝账面；UTC 日界）。
pub struct UsageStore {
    path: PathBuf,
    ledger: UsageLedger,
}

impl UsageStore {
    /// 装载（派生数据：损坏注记后重建）。
    pub fn load(path: &Path) -> (Self, Option<String>) {
        if let Ok(raw) = std::fs::read_to_string(path) {
            match parse_json::<UsageLedger>(&raw) {
                Ok(l) => {
                    return (
                        Self {
                            path: path.to_path_buf(),
                            ledger: l,
                        },
                        None,
                    );
                }
                Err(e) => {
                    return (
                        Self {
                            path: path.to_path_buf(),
                            ledger: UsageLedger::default(),
                        },
                        Some(format!("用量账本损坏（派生数据，注记后重建）: {e}")),
                    );
                }
            }
        }
        (
            Self {
                path: path.to_path_buf(),
                ledger: UsageLedger::default(),
            },
            None,
        )
    }

    /// 记一笔（写透——熔断决策依赖账面即时性）。
    pub fn add(&mut self, input_tokens: u64, output_tokens: u64) -> Result<(), String> {
        let key = utc_date_key(crate::timeutil::now_ms());
        let day = self.ledger.days.entry(key).or_default();
        day.input_tokens += input_tokens;
        day.output_tokens += output_tokens;
        day.llm_calls += 1;
        write_json_pretty(&self.path, &self.ledger)
    }

    /// 当日累计 token（保险丝判断输入）。
    pub fn today_total(&self) -> u64 {
        let key = utc_date_key(crate::timeutil::now_ms());
        self.ledger.days.get(&key).map(UsageDay::total).unwrap_or(0)
    }

    /// 今日账面（status 投影）。
    pub fn today(&self) -> UsageDay {
        let key = utc_date_key(crate::timeutil::now_ms());
        self.ledger.days.get(&key).cloned().unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// 目标注册表（批次二——数据集内隔离，随 attack 树生灭）
// ---------------------------------------------------------------------------

/// 目标注册表存储：内存权威副本 + targets.json 写透。
/// 装载种子：缺席/空 = 自动补本机目标（扫描锚点，不可禁用/移除）；
/// 损坏 = 换名留档 + 种子重建 + 诚实注记（注册表小而关键——坏文件不炸
/// 引擎也不静默吞）。
pub struct TargetStore {
    path: PathBuf,
    registry: crate::model::TargetRegistry,
}

impl TargetStore {
    /// 装载。返回 (store, 诚实注记)。
    pub fn load(path: &Path) -> (Self, Option<String>) {
        if let Ok(raw) = std::fs::read_to_string(path)
            && !raw.trim().is_empty()
        {
            match serde_json::from_str::<crate::model::TargetRegistry>(
                raw.trim_start_matches('\u{feff}'),
            ) {
                Ok(r) => {
                    let mut store = Self {
                        path: path.to_path_buf(),
                        registry: r,
                    };
                    // 本机锚点恒在册：扫描锚点是引擎硬闸（不可禁用/移除）护
                    // 住的，但手改/半写文件仍可能缺它——缺则内存补种 + 诚实
                    // 注记（不回写盘：装载零写副作用，首次变更自然落盘）。
                    if store.by_id(crate::model::LOCAL_TARGET_ID).is_none() {
                        store
                            .registry
                            .targets
                            .insert(0, crate::model::Target::local_default());
                        let note =
                            "targets.json 缺本机锚点（已内存补种——首次变更时随册写透）".to_string();
                        return (store, Some(note));
                    }
                    return (store, None);
                }
                Err(e) => {
                    // 换名留档（targets.corrupt-<ts>.json）+ 种子重建。
                    let stamp = crate::timeutil::now_ms();
                    let backup = path.with_file_name(format!("targets.corrupt-{stamp}.json"));
                    let _ = std::fs::rename(path, &backup);
                    let note = format!(
                        "targets.json 损坏（留档 {}，种子重建）: {e}",
                        backup.display()
                    );
                    return (Self::fresh_seeded(path), Some(note));
                }
            }
        }
        (Self::fresh_seeded(path), None)
    }

    fn fresh_seeded(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            registry: crate::model::TargetRegistry {
                schema_version: crate::model::SCHEMA_VERSION,
                targets: vec![crate::model::Target::local_default()],
            },
        }
    }

    /// 全量注册表访问（测试与批次 B/C 目标语境消费；投影面走 roster）。
    #[allow(dead_code)]
    pub fn get(&self) -> &crate::model::TargetRegistry {
        &self.registry
    }

    pub fn by_id(&self, target_id: &str) -> Option<&crate::model::Target> {
        self.registry
            .targets
            .iter()
            .find(|t| t.target_id == target_id)
    }
    /// 花名册投影（removed 软删不入列——留档只在盘上）。
    pub fn roster(&self) -> Vec<&crate::model::Target> {
        self.registry
            .targets
            .iter()
            .filter(|t| t.status != crate::model::target_status::REMOVED)
            .collect()
    }

    /// 新目标（fail-loud 校验：名称非空 ≤64 字符且不与在册重名；host 非
    /// 空 ≤256 字符）。target_id 机械生成（tgt-<ms>-<seq>）。
    pub fn add(&mut self, name: &str, host: &str) -> Result<crate::model::Target, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 {
            return Err("目标名称必须非空且 ≤64 字符".to_string());
        }
        let host = host.trim();
        if host.is_empty() || host.chars().count() > 256 {
            return Err("目标 host 必须非空且 ≤256 字符".to_string());
        }
        if self
            .registry
            .targets
            .iter()
            .any(|t| t.status != crate::model::target_status::REMOVED && t.name == name)
        {
            return Err(format!("目标名重复: {name}（在册目标名不可重名）"));
        }
        let t = crate::model::Target {
            schema_version: crate::model::SCHEMA_VERSION,
            target_id: crate::model::new_id("tgt"),
            name: name.to_string(),
            direction: crate::model::direction::WEB.to_string(),
            status: crate::model::target_status::ACTIVE.to_string(),
            host: host.to_string(),
        };
        let mut next = self.registry.clone();
        next.targets.push(t.clone());
        // 写透先行：盘上落定才提交内存副本（失败时内存不领先盘上——
        // 否则重试 add 会被「只在内存里」的幽灵挡成重名）。
        self.persist_value(&next)?;
        self.registry = next;
        Ok(t)
    }

    /// 生命周期状态转移（active/disabled/removed；removed 软删留档）。
    pub fn set_status(
        &mut self,
        target_id: &str,
        status: &str,
    ) -> Result<crate::model::Target, String> {
        if !crate::model::target_status::ALL.contains(&status) {
            return Err(format!(
                "非法目标状态: {status}（允许 {:?}）",
                crate::model::target_status::ALL
            ));
        }
        let mut next = self.registry.clone();
        let t = next
            .targets
            .iter_mut()
            .find(|t| t.target_id == target_id)
            .ok_or_else(|| format!("目标不存在: {target_id}"))?;
        t.status = status.to_string();
        let out = t.clone();
        self.persist_value(&next)?;
        self.registry = next;
        Ok(out)
    }

    /// 整册写透（persist-first：注册表很小，克隆代价可忽略）。
    fn persist_value(&self, registry: &crate::model::TargetRegistry) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("目标注册表目录创建失败: {e}"))?;
        }
        write_json_pretty(&self.path, registry)
    }
}

// ---------------------------------------------------------------------------
// 数据集状态（批次二 D5——比赛数据集生命周期）
// ---------------------------------------------------------------------------

/// 数据集状态存储：内存权威副本 + dataset.json 写透。
/// 缺席 = 默认 idle（首装未开赛；写透延迟到首次变更——派生加载零 IO 噪声）；
/// 损坏 = 换名留档 + 默认重建 + 诚实注记。
pub struct DatasetStore {
    path: PathBuf,
    dataset: crate::model::Dataset,
}

impl DatasetStore {
    /// 装载。返回 (store, 诚实注记)。
    pub fn load(path: &Path) -> (Self, Option<String>) {
        if let Ok(raw) = std::fs::read_to_string(path)
            && !raw.trim().is_empty()
        {
            match serde_json::from_str::<crate::model::Dataset>(raw.trim_start_matches('\u{feff}'))
            {
                Ok(d) => {
                    return (
                        Self {
                            path: path.to_path_buf(),
                            dataset: d,
                        },
                        None,
                    );
                }
                Err(e) => {
                    let stamp = crate::timeutil::now_ms();
                    let backup = path.with_file_name(format!("dataset.corrupt-{stamp}.json"));
                    let _ = std::fs::rename(path, &backup);
                    let note = format!(
                        "dataset.json 损坏（留档 {}，默认重建）: {e}",
                        backup.display()
                    );
                    return (
                        Self::fresh(path, crate::model::dataset_state::IDLE),
                        Some(note),
                    );
                }
            }
        }
        (Self::fresh(path, crate::model::dataset_state::IDLE), None)
    }

    fn fresh(path: &Path, state: &str) -> Self {
        Self {
            path: path.to_path_buf(),
            dataset: crate::model::Dataset::fresh(state),
        }
    }

    pub fn get(&self) -> &crate::model::Dataset {
        &self.dataset
    }

    /// 就地变更 + 写透（updated_ms 随动）。**写透先行**：盘上落定才提交
    /// 内存副本——写盘失败时内存不领先盘上，重试 update 不会在内存里重复
    /// 追加史（dataset_archive 的失败重试恰是这条路径）。
    pub fn update(&mut self, f: impl FnOnce(&mut crate::model::Dataset)) -> Result<(), String> {
        let mut next = self.dataset.clone();
        f(&mut next);
        next.updated_ms = crate::timeutil::now_ms();
        self.persist_value(&next)?;
        self.dataset = next;
        Ok(())
    }

    /// 整体替换 + 写透（数据集手术后的新数据集落盘；写透先行同 update）。
    pub fn replace(&mut self, dataset: crate::model::Dataset) -> Result<(), String> {
        self.persist_value(&dataset)?;
        self.dataset = dataset;
        Ok(())
    }

    fn persist_value(&self, dataset: &crate::model::Dataset) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("数据集文件目录创建失败: {e}"))?;
        }
        write_json_pretty(&self.path, dataset)
    }
}

// ---------------------------------------------------------------------------
// 关键事件文件（批次二 D2——gateway 通用桥 tail 消费）
// ---------------------------------------------------------------------------

/// 事件文件轮转帽（行数）。
pub const EVENTS_ROTATE_LINES: u64 = 2000;

/// 关键事件追加存储（`events.jsonl`，2000 行轮转留一代 `events.1.jsonl`）。
/// 行形态 `{seq, ts_ms, type, target_id?, payload}`；seq 引擎内单调
/// （装载期从尾行回读——重启不断号）。append 内部互斥（扫描线程与工具
/// 线程并发写）。
pub struct EventsStore {
    path: PathBuf,
    rotated_path: PathBuf,
    inner: Mutex<EventsInner>,
}

/// 尾读事件文件 → 内部状态（seq 取最大可解析值 + 行数）。
fn tail_read_inner(path: &Path) -> EventsInner {
    let mut inner = EventsInner::default();
    if let Ok(raw) = std::fs::read_to_string(path) {
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            inner.lines += 1;
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line)
                && let Some(s) = v.get("seq").and_then(|x| x.as_u64())
            {
                inner.seq = inner.seq.max(s);
            }
        }
    }
    inner
}

/// 装载态：当前文件空/缺席（轮转改名后崩溃、尚未重建）时回读留档代取
/// seq 高水位——「重启不断号」的兜底；行数只认当前文件。
fn tail_state(path: &Path, rotated_path: &Path) -> EventsInner {
    let mut inner = tail_read_inner(path);
    if inner.seq == 0 {
        inner.seq = tail_read_inner(rotated_path).seq;
    }
    inner
}

#[derive(Debug, Default)]
struct EventsInner {
    seq: u64,
    lines: u64,
}

impl EventsStore {
    /// 装载（尾读 seq + 行数——文件帽 2000 行小，整读零成本）。
    pub fn load(path: PathBuf, rotated_path: PathBuf) -> Self {
        let inner = tail_state(&path, &rotated_path);
        Self {
            path,
            rotated_path,
            inner: Mutex::new(inner),
        }
    }

    /// 重新装载（数据集手术后调用——新事件文件从头计数）。
    ///
    /// **游标语义约束（事件桥消费方必须遵守）**：数据集换代后 `seq` 从头
    /// 计数（每份归档副本自洽，不留跨代空洞）——桥游标不得按 seq 水位续读
    /// （换代后新事件的 seq 小于旧水位，会被整段漏读），必须用**字节偏移**
    /// 做游标，并在文件收缩/消失（换代/轮转）时重置。
    pub fn reload(&self) {
        let mut inner = self.inner.lock();
        *inner = tail_state(&self.path, &self.rotated_path);
    }

    /// 追加一条事件，返回分配的 seq。轮转：行数触顶先把现文件改名留
    /// 一代（旧一代删除），再写新文件。
    pub fn append(
        &self,
        type_: &str,
        target_id: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<u64, String> {
        let mut inner = self.inner.lock();
        inner.seq += 1;
        let mut line = serde_json::json!({
            "seq": inner.seq,
            "ts_ms": crate::timeutil::now_ms(),
            "type": type_,
        });
        if let Some(t) = target_id {
            line["target_id"] = serde_json::Value::String(t.to_string());
        }
        line["payload"] = payload;
        if inner.lines >= EVENTS_ROTATE_LINES {
            let _ = std::fs::remove_file(&self.rotated_path);
            std::fs::rename(&self.path, &self.rotated_path)
                .map_err(|e| format!("事件轮转失败: {e}"))?;
            inner.lines = 0;
        }
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("事件文件打开失败 {}: {e}", self.path.display()))?;
        writeln!(f, "{line}").map_err(|e| format!("事件写盘失败: {e}"))?;
        inner.lines += 1;
        Ok(inner.seq)
    }

    /// TTL 回收（批次二）：ts_ms 早于 cutoff 的行剔除（重写保留侧）。
    /// 返回剔除行数。**全部过期时保留最新一行**——它是 seq 高水位锚（行
    /// 全删后号段无据可查，重启续号会回卷、消费者游标对不上号）；该行下轮
    /// 仍作为锚保留，不算回收失败。
    pub fn retain_after(&self, cutoff_ms: u64) -> Result<usize, String> {
        let mut inner = self.inner.lock();
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return Ok(0);
        };
        let mut kept: Vec<&str> = Vec::new();
        // 最新可解析 seq 行（高水位锚候选——追加序即号序）。
        let mut newest: Option<&str> = None;
        let mut removed = 0usize;
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                removed += 1; // 不可解析行按旧行剔除
                continue;
            };
            if v.get("seq").and_then(|s| s.as_u64()).is_some() {
                newest = Some(line);
            }
            match v.get("ts_ms").and_then(|t| t.as_u64()) {
                Some(t) if t >= cutoff_ms => kept.push(line),
                _ => removed += 1,
            }
        }
        if kept.is_empty()
            && let Some(mark) = newest
        {
            kept.push(mark);
            removed -= 1;
        }
        if removed > 0 {
            let mut out = kept.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            std::fs::write(&self.path, out).map_err(|e| format!("事件文件重写失败: {e}"))?;
            inner.lines = kept.len() as u64;
        }
        Ok(removed)
    }

    /// 当前 seq（观测面——批次 D 事件面/测试消费）。
    #[allow(dead_code)]
    pub fn seq_now(&self) -> u64 {
        self.inner.lock().seq
    }
}

// ---------------------------------------------------------------------------
// 侦察快照与服务面探测存储（批次 B）
// ---------------------------------------------------------------------------

/// 探测史册行帽（超出裁最旧——与事件轮转同族的容量纪律）。
pub const PROBE_HISTORY_CAP: usize = 200;

/// 侦察快照存储（无状态——每快照一文件，路径派生；列装即枚举）。
pub struct ReconStore;

impl ReconStore {
    fn snap_path(dir: &Path, recon_id: &str) -> Result<PathBuf, String> {
        id_path(dir, recon_id, ".json", "快照")
    }

    /// 保存快照（写透）。
    pub fn save(dir: &Path, snap: &crate::model::ReconSnapshot) -> Result<(), String> {
        write_json_pretty(&Self::snap_path(dir, &snap.recon_id)?, snap)
    }

    /// 读单份快照（缺席 = None；破损 = honest Err——快照消费是 diff 决策
    /// 面，坏数据比没数据更危险）。
    pub fn load(dir: &Path, recon_id: &str) -> Result<Option<crate::model::ReconSnapshot>, String> {
        let path = Self::snap_path(dir, recon_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw =
            std::fs::read_to_string(&path).map_err(|e| format!("快照读取失败 {recon_id}: {e}"))?;
        parse_json(&raw)
            .map(Some)
            .map_err(|e| format!("快照解析失败 {recon_id}: {e}"))
    }

    /// 列装（created_ms 升序——read_dir 显式排序；破损文件跳过并进注记，
    /// 单坏文件不毁清单）。
    pub fn list(dir: &Path) -> (Vec<crate::model::ReconSnapshot>, Vec<String>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (items, notes); // 目录缺席 = 首跑
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let path = dir.join(&n);
            let Ok(raw) = std::fs::read_to_string(&path) else {
                notes.push(format!("recons/{n}: 读取失败"));
                continue;
            };
            match parse_json::<crate::model::ReconSnapshot>(&raw) {
                Ok(s) => items.push(s),
                Err(e) => notes.push(format!("recons/{n}: {e}")),
            }
        }
        items.sort_by_key(|s| s.created_ms);
        (items, notes)
    }
}

/// 服务面探测存储（每目标一份最新 + 一份追加史册）。
pub struct ProbeStore;

impl ProbeStore {
    fn latest_path(dir: &Path, target_id: &str) -> Result<PathBuf, String> {
        id_path(dir, target_id, ".json", "探测")
    }

    fn history_path(dir: &Path, target_id: &str) -> Result<PathBuf, String> {
        id_path(dir, target_id, ".history.jsonl", "探测史册")
    }

    /// 读最新报告（缺席 = None——首测无基线）。
    pub fn latest(
        dir: &Path,
        target_id: &str,
    ) -> Result<Option<crate::model::ProbeReport>, String> {
        let path = Self::latest_path(dir, target_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("探测报告读取失败 {target_id}: {e}"))?;
        parse_json(&raw)
            .map(Some)
            .map_err(|e| format!("探测报告解析失败 {target_id}: {e}"))
    }

    /// 保存最新 + 追加史册（史册触帽重写保最新 CAP 行；追加失败不吞最新
    /// 报告保存——最新是权威面，史册是回溯面）。
    pub fn record(dir: &Path, report: &crate::model::ProbeReport) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        let latest_p = match Self::latest_path(dir, &report.target_id) {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                return Err(errors);
            }
        };
        if let Err(e) = write_json_pretty(&latest_p, report) {
            errors.push(e);
        }
        let line = serde_json::to_string(report).unwrap_or_default();
        if line.is_empty() {
            errors.push("探测报告序列化失败（史册未追加）".to_string());
            return Err(errors);
        }
        let hpath = match Self::history_path(dir, &report.target_id) {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                return Err(errors);
            }
        };
        let append = || -> Result<(), String> {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&hpath)
                .map_err(|e| format!("探测史册打开失败 {}: {e}", hpath.display()))?;
            writeln!(f, "{line}").map_err(|e| format!("探测史册写盘失败: {e}"))
        };
        if let Err(e) = append() {
            errors.push(e);
        }
        // 触帽裁剪（读全量保最新 CAP 行重写；失败注记不回滚追加）。
        if let Ok(raw) = std::fs::read_to_string(&hpath) {
            let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
            if lines.len() > PROBE_HISTORY_CAP {
                let keep = &lines[lines.len() - PROBE_HISTORY_CAP..];
                let mut out = keep.join("\n");
                out.push('\n');
                if let Err(e) = std::fs::write(&hpath, out) {
                    errors.push(format!("探测史册裁剪失败: {e}"));
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// 史册回溯（追加序 = 时间序，升序返回；破损行跳过计注记）。
    pub fn history(dir: &Path, target_id: &str) -> (Vec<crate::model::ProbeReport>, usize) {
        let mut items = Vec::new();
        let mut skipped = 0usize;
        // 非法 id（理论不可达——目标 id 全自铸/常量）诚实空返不猜。
        let Ok(hpath) = Self::history_path(dir, target_id) else {
            return (items, skipped);
        };
        let Ok(raw) = std::fs::read_to_string(hpath) else {
            return (items, skipped);
        };
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<crate::model::ProbeReport>(line) {
                Ok(r) => items.push(r),
                Err(_) => skipped += 1,
            }
        }
        (items, skipped)
    }
}

// ---------------------------------------------------------------------------
// 入口与缴获存储（批次 C——一实体一文件 + 缴获内容旁车）
// ---------------------------------------------------------------------------

/// 入口存储（无状态——一入口一文件，路径派生；列装即枚举。编辑写透先行
/// 由引擎侧持读-改-写节律保证——store 只做纯读写）。
pub struct EntryStore;

impl EntryStore {
    fn entry_path(dir: &Path, entry_id: &str) -> Result<PathBuf, String> {
        id_path(dir, entry_id, ".json", "入口")
    }

    /// 保存入口（写透）。
    pub fn save(dir: &Path, entry: &crate::model::Entry) -> Result<(), String> {
        write_json_pretty(&Self::entry_path(dir, &entry.entry_id)?, entry)
    }

    /// 读单入口（缺席 = None；破损 = honest Err——入口是操作员工作产物，
    /// 坏数据比没数据更危险；origin/探活态词表越界 = 表损坏 loud）。
    pub fn load(dir: &Path, entry_id: &str) -> Result<Option<crate::model::Entry>, String> {
        let path = Self::entry_path(dir, entry_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw =
            std::fs::read_to_string(&path).map_err(|e| format!("入口读取失败 {entry_id}: {e}"))?;
        let e: crate::model::Entry =
            parse_json(&raw).map_err(|err| format!("入口解析失败 {entry_id}: {err}"))?;
        if !crate::model::entry_origin::ALL.contains(&e.origin.as_str()) {
            return Err(format!(
                "入口来源词表越界: {}（{entry_id}）——表损坏（允许 {}）",
                e.origin,
                crate::model::entry_origin::ALL.join("|")
            ));
        }
        if !crate::model::entry_probe_status::ALL.contains(&e.probe.status.as_str()) {
            return Err(format!(
                "入口探活态词表越界: {}（{entry_id}）——表损坏（允许 {}）",
                e.probe.status,
                crate::model::entry_probe_status::ALL.join("|")
            ));
        }
        Ok(Some(e))
    }

    /// 删除入口文件（缺席 = Ok(false)——幂等）。
    pub fn delete(dir: &Path, entry_id: &str) -> Result<bool, String> {
        let path = Self::entry_path(dir, entry_id)?;
        if !path.exists() {
            return Ok(false);
        }
        std::fs::remove_file(&path)
            .map(|_| true)
            .map_err(|e| format!("入口删除失败 {entry_id}: {e}"))
    }

    /// 列装（created_ms 升序——read_dir 显式排序；破损文件跳过并进注记）。
    pub fn list(dir: &Path) -> (Vec<crate::model::Entry>, Vec<String>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (items, notes); // 目录缺席 = 首跑
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let path = dir.join(&n);
            let Ok(raw) = std::fs::read_to_string(&path) else {
                notes.push(format!("entries/{n}: 读取失败"));
                continue;
            };
            match parse_json::<crate::model::Entry>(&raw) {
                Ok(e) => items.push(e),
                Err(e) => notes.push(format!("entries/{n}: {e}")),
            }
        }
        items.sort_by_key(|e| e.created_ms);
        (items, notes)
    }
}

/// 动作运行史存储（run_id 一文件；帽裁最旧由 engine 落档路径执行）。
pub struct ActionRunStore;

impl ActionRunStore {
    fn run_path(dir: &Path, run_id: &str) -> Result<PathBuf, String> {
        id_path(dir, run_id, ".json", "动作运行")
    }

    /// 保存运行记录（写透）。
    pub fn save(dir: &Path, run: &crate::model::ActionRun) -> Result<(), String> {
        write_json_pretty(&Self::run_path(dir, &run.run_id)?, run)
    }

    /// 读单条运行记录（缺席 = None；破损 = honest Err——审计面坏数据必须可见）。
    pub fn load(dir: &Path, run_id: &str) -> Result<Option<crate::model::ActionRun>, String> {
        let path = Self::run_path(dir, run_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("运行记录读取失败 {run_id}: {e}"))?;
        let r: crate::model::ActionRun =
            parse_json(&raw).map_err(|err| format!("运行记录解析失败 {run_id}: {err}"))?;
        Ok(Some(r))
    }

    /// 列装（started_ms 降序——新在前；破损文件跳过并进注记）。
    pub fn list(dir: &Path) -> (Vec<crate::model::ActionRun>, Vec<String>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (items, notes); // 目录缺席 = 首跑
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let path = dir.join(&n);
            let Ok(raw) = std::fs::read_to_string(&path) else {
                notes.push(format!("action_runs/{n}: 读取失败"));
                continue;
            };
            match parse_json::<crate::model::ActionRun>(&raw) {
                Ok(r) => items.push(r),
                Err(e) => notes.push(format!("action_runs/{n}: {e}")),
            }
        }
        items.sort_by_key(|b| std::cmp::Reverse(b.started_ms));
        (items, notes)
    }
}

/// 流水线运行实例存储（每步完成写透——运行中可读进度；终态一次收口）。
pub struct PipeRunStore;

impl PipeRunStore {
    fn run_path(dir: &Path, run_id: &str) -> Result<PathBuf, String> {
        id_path(dir, run_id, ".json", "流水线运行")
    }

    /// 保存运行实例（写透）。
    pub fn save(dir: &Path, run: &crate::model::PipeRun) -> Result<(), String> {
        write_json_pretty(&Self::run_path(dir, &run.run_id)?, run)
    }

    /// 读单条运行实例（缺席 = None；破损 = honest Err）。
    pub fn load(dir: &Path, run_id: &str) -> Result<Option<crate::model::PipeRun>, String> {
        let path = Self::run_path(dir, run_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("运行实例读取失败 {run_id}: {e}"))?;
        let r: crate::model::PipeRun =
            parse_json(&raw).map_err(|err| format!("运行实例解析失败 {run_id}: {err}"))?;
        Ok(Some(r))
    }

    /// 列装（started_ms 降序——新在前；破损文件跳过并进注记）。
    pub fn list(dir: &Path) -> (Vec<crate::model::PipeRun>, Vec<String>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (items, notes); // 目录缺席 = 首跑
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let path = dir.join(&n);
            let Ok(raw) = std::fs::read_to_string(&path) else {
                notes.push(format!("pipe_runs/{n}: 读取失败"));
                continue;
            };
            match parse_json::<crate::model::PipeRun>(&raw) {
                Ok(r) => items.push(r),
                Err(e) => notes.push(format!("pipe_runs/{n}: {e}")),
            }
        }
        items.sort_by_key(|b| std::cmp::Reverse(b.started_ms));
        (items, notes)
    }
}

/// 诊断档存储（批次五 B——一次诊断一文件，文件名带 ts 前缀新在前）。
pub struct DiagStore;

impl DiagStore {
    /// BUG-20261216-002：id → 路径统一过 id_path 闸（caller id 与自铸 id
    /// 同纪律——check_id 在单点闸死掉路径分隔符/盘符冒号）。
    fn diag_path(dir: &Path, diag_id: &str) -> Result<PathBuf, String> {
        id_path(dir, diag_id, ".json", "诊断档")
    }

    /// 保存诊断档（写透）。
    pub fn save(dir: &Path, rec: &crate::model::DiagRecord) -> Result<(), String> {
        write_json_pretty(&Self::diag_path(dir, &rec.diag_id)?, rec)
    }

    /// 读单份诊断档（缺席 = None；破损 = honest Err）——批次五 C 战报导
    /// 出消费（records/ 整编）。
    #[allow(dead_code)]
    pub fn load(dir: &Path, diag_id: &str) -> Result<Option<crate::model::DiagRecord>, String> {
        let path = Self::diag_path(dir, diag_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw =
            std::fs::read_to_string(&path).map_err(|e| format!("诊断档读取失败 {diag_id}: {e}"))?;
        let r: crate::model::DiagRecord =
            parse_json(&raw).map_err(|err| format!("诊断档解析失败 {diag_id}: {err}"))?;
        Ok(Some(r))
    }

    /// 列装（diag_id 降序——ts 前缀新在前；破损文件跳过并进注记）——
    /// 批次五 C 战报导出消费（records/ 整编）。
    #[allow(dead_code)]
    pub fn list(dir: &Path) -> (Vec<crate::model::DiagRecord>, Vec<String>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (items, notes); // 目录缺席 = 首跑
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let path = dir.join(&n);
            let Ok(raw) = std::fs::read_to_string(&path) else {
                notes.push(format!("diagnostics/{n}: 读取失败"));
                continue;
            };
            match parse_json::<crate::model::DiagRecord>(&raw) {
                Ok(r) => items.push(r),
                Err(e) => notes.push(format!("diagnostics/{n}: {e}")),
            }
        }
        items.reverse(); // 文件名 ts 前缀升序 → 降序（新在前）
        (items, notes)
    }
}

/// 缴获存储（元数据一文件 + 内容旁车文件——base64 解码后的原始字节）。
pub struct CaptureStore;

impl CaptureStore {
    /// BUG-20261216-002：capture_id（capture_confirm/capture_leverage 的
    /// 工具入参）直达本函数——必须过 id_path 闸，裸 join = 跨目录读 oracle
    /// + 条件性跨目录覆写（confirm 臂 update）。
    fn meta_path(dir: &Path, capture_id: &str) -> Result<PathBuf, String> {
        id_path(dir, capture_id, ".json", "缴获")
    }

    /// 内容旁车文件名（`<capture_id>_<name>`——id 前缀防重名覆盖）。
    pub fn content_rel_name(capture_id: &str, name: &str) -> String {
        format!("{capture_id}_{name}")
    }

    /// 入库（内容 + 元数据双写；内容先落——元数据是索引，缺内容不立目）。
    pub fn store(
        dir: &Path,
        capture: &crate::model::Capture,
        content: &[u8],
    ) -> Result<(), String> {
        let cpath = dir.join(&capture.rel_path);
        std::fs::write(&cpath, content)
            .map_err(|e| format!("缴获内容写盘失败 {}: {e}", cpath.display()))?;
        if let Err(e) = write_json_pretty(&Self::meta_path(dir, &capture.capture_id)?, capture) {
            let _ = std::fs::remove_file(&cpath); // 元数据写盘失败回滚内容（不留孤儿旁车）
            return Err(e);
        }
        Ok(())
    }

    /// 读元数据（缺席 = None；破损/状态词表越界 = honest Err——表损坏 loud）。
    pub fn load(dir: &Path, capture_id: &str) -> Result<Option<crate::model::Capture>, String> {
        let path = Self::meta_path(dir, capture_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("缴获读取失败 {capture_id}: {e}"))?;
        let c: crate::model::Capture =
            parse_json(&raw).map_err(|err| format!("缴获解析失败 {capture_id}: {err}"))?;
        if !crate::model::capture_status::ALL.contains(&c.status.as_str()) {
            return Err(format!(
                "缴获状态词表越界: {}（{capture_id}）——表损坏（允许 {}）",
                c.status,
                crate::model::capture_status::ALL.join("|")
            ));
        }
        Ok(Some(c))
    }

    /// 读内容旁车（rel_path 是 captures/ 树内相对名——越界名诚实拒）。
    /// 批次 D 载荷库面板接线内容预览时消费（当前批次 C 契约：缴获区只有
    /// 表单/清单/确认按钮，无内容预览）。
    #[allow(dead_code)]
    pub fn read_content(dir: &Path, rel_path: &str) -> Result<Vec<u8>, String> {
        if rel_path.contains("..") || rel_path.contains('/') || rel_path.contains('\\') {
            return Err(format!("缴获内容路径非法（树内平文件）: {rel_path}"));
        }
        let path = dir.join(rel_path);
        if !path.is_file() {
            return Err(format!("缴获内容文件缺失: {rel_path}"));
        }
        std::fs::read(&path).map_err(|e| format!("缴获内容读取失败 {rel_path}: {e}"))
    }

    /// 更新元数据（确认转入口——status/confirmed_entry_id）。
    pub fn update(dir: &Path, capture: &crate::model::Capture) -> Result<(), String> {
        write_json_pretty(&Self::meta_path(dir, &capture.capture_id)?, capture)
    }

    /// 列装（created_ms 升序；破损元数据跳过并进注记）。
    pub fn list(dir: &Path) -> (Vec<crate::model::Capture>, Vec<String>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (items, notes);
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let path = dir.join(&n);
            let Ok(raw) = std::fs::read_to_string(&path) else {
                notes.push(format!("captures/{n}: 读取失败"));
                continue;
            };
            match parse_json::<crate::model::Capture>(&raw) {
                Ok(c) => items.push(c),
                Err(e) => notes.push(format!("captures/{n}: {e}")),
            }
        }
        items.sort_by_key(|c| c.created_ms);
        (items, notes)
    }
}

// ---------------------------------------------------------------------------
// 得分物与提交通道存储（批次 D——一 flag 一文件 + 通道单例文件）
// ---------------------------------------------------------------------------

/// 得分物存储（无状态——一 flag 一文件，路径派生；列装即枚举）。
pub struct FlagStore;

impl FlagStore {
    /// BUG-20261216-002：flag_id 现态由 list 内存锚解析（用户 id 不直达），
    /// 但单点闸纪律要求路径拼接统一过 id_path——防后续接线绕过锚点直读。
    fn flag_path(dir: &Path, flag_id: &str) -> Result<PathBuf, String> {
        id_path(dir, flag_id, ".json", "得分物")
    }

    /// 保存得分物（写透；新增与状态转移共用）。
    pub fn save(dir: &Path, flag: &crate::model::Flag) -> Result<(), String> {
        write_json_pretty(&Self::flag_path(dir, &flag.flag_id)?, flag)
    }

    /// 读单条（缺席 = None；破损/状态词表越界 = honest Err——台账是操作员
    /// 工作产物，坏数据比没数据更危险）。批次 D 工具面走 list + 内存锚；
    /// flag 详情/单条转移面接线时消费（与 CaptureStore::read_content 同款
    /// 预置面注记）。
    #[allow(dead_code)]
    pub fn load(dir: &Path, flag_id: &str) -> Result<Option<crate::model::Flag>, String> {
        let path = Self::flag_path(dir, flag_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let raw =
            std::fs::read_to_string(&path).map_err(|e| format!("得分物读取失败 {flag_id}: {e}"))?;
        let f: crate::model::Flag =
            parse_json(&raw).map_err(|err| format!("得分物解析失败 {flag_id}: {err}"))?;
        if !crate::model::flag_state::ALL.contains(&f.state.as_str()) {
            return Err(format!(
                "得分物状态词表越界: {}（{flag_id}）——表损坏（允许 {}）",
                f.state,
                crate::model::flag_state::ALL.join("|")
            ));
        }
        Ok(Some(f))
    }

    /// 列装（first_seen_ms 升序——read_dir 显式排序；破损文件跳过并进注记）。
    pub fn list(dir: &Path) -> (Vec<crate::model::Flag>, Vec<String>) {
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return (items, notes); // 目录缺席 = 首跑
        };
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for n in names {
            let path = dir.join(&n);
            let Ok(raw) = std::fs::read_to_string(&path) else {
                notes.push(format!("flags/{n}: 读取失败"));
                continue;
            };
            match parse_json::<crate::model::Flag>(&raw) {
                Ok(f) => {
                    // 词表校验与 load 同源——「表损坏」语义在两条路径一致，
                    // 越界态列装出去会让引擎状态机面对未知态。
                    if crate::model::flag_state::ALL.contains(&f.state.as_str()) {
                        items.push(f);
                    } else {
                        notes.push(format!(
                            "flags/{n}: 状态词表越界 {}（允许 {}）",
                            f.state,
                            crate::model::flag_state::ALL.join("|")
                        ));
                    }
                }
                Err(e) => notes.push(format!("flags/{n}: {e}")),
            }
        }
        items.sort_by_key(|f| f.first_seen_ms);
        (items, notes)
    }
}

/// 提交通道存储（单例文件；缺席 = 缺省档「未配置」，损坏 = honest Err
/// ——通道是操作员配置的权威面，静默回默认会丢自检史与凭据别名）。
pub struct ChannelStore;

impl ChannelStore {
    /// 读通道（缺席 = 缺省档）。
    pub fn load(path: &Path) -> Result<crate::model::SubmitChannel, String> {
        if !path.is_file() {
            return Ok(crate::model::SubmitChannel::default_channel());
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("提交通道读取失败 {}: {e}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(crate::model::SubmitChannel::default_channel());
        }
        parse_json(&raw)
            .map_err(|e| format!("提交通道解析失败 {}: {e}（需人工修复）", path.display()))
    }

    /// 写通道（写透）。
    pub fn save(path: &Path, channel: &crate::model::SubmitChannel) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("提交通道目录创建失败: {e}"))?;
        }
        write_json_pretty(path, channel)
    }
}

// ---------------------------------------------------------------------------
// 行动计划 + 调度表存储（批次 C——<config>/plans.json、schedules.json；
// 数据文件语义：保存即校验在 model 层，这里管读写 + 损坏诚实注记；
// mtime 热重载在 engine 调度器侧统一）
// ---------------------------------------------------------------------------

/// 计划表文件封套。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PlansFile {
    schema_version: u32,
    plans: Vec<crate::model::Plan>,
}

/// 行动计划存储。
pub struct PlanStore;

impl PlanStore {
    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join("plans.json")
    }

    /// 读全部计划（缺席 = 空；损坏 = honest Err——计划是免审自动化凭证，
    /// 静默回空 = 凭证蒸发，不可接受）。
    pub fn load(config_dir: &Path) -> Result<Vec<crate::model::Plan>, String> {
        let path = Self::path(config_dir);
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("计划表读取失败 {}: {e}", path.display()))?;
        let f: PlansFile = parse_json(&raw)
            .map_err(|e| format!("计划表解析失败 {}: {e}（需人工修复）", path.display()))?;
        if f.schema_version != crate::model::PLAN_SCHEMA_VERSION {
            return Err(format!(
                "计划表 schema_version={}：本引擎只认 v{}",
                f.schema_version,
                crate::model::PLAN_SCHEMA_VERSION
            ));
        }
        Ok(f.plans)
    }

    /// 写全部计划（整文件重写——条目级并发由 engine 侧互斥保证）。
    pub fn save(config_dir: &Path, plans: &[crate::model::Plan]) -> Result<(), String> {
        let f = PlansFile {
            schema_version: crate::model::PLAN_SCHEMA_VERSION,
            plans: plans.to_vec(),
        };
        write_json_pretty(&Self::path(config_dir), &f)
    }
}

/// 调度表文件封套。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SchedulesFile {
    schema_version: u32,
    schedules: Vec<crate::model::Schedule>,
}

/// 调度表存储。
pub struct ScheduleStore;

impl ScheduleStore {
    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join("schedules.json")
    }

    /// 读全部调度（缺席 = 空；损坏 = honest Err——调度表静默蒸发 = 自动化
    /// 停摆无人知晓）。
    pub fn load(config_dir: &Path) -> Result<Vec<crate::model::Schedule>, String> {
        let path = Self::path(config_dir);
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("调度表读取失败 {}: {e}", path.display()))?;
        let f: SchedulesFile = parse_json(&raw)
            .map_err(|e| format!("调度表解析失败 {}: {e}（需人工修复）", path.display()))?;
        if f.schema_version != crate::model::SCHED_SCHEMA_VERSION {
            return Err(format!(
                "调度表 schema_version={}：本引擎只认 v{}",
                f.schema_version,
                crate::model::SCHED_SCHEMA_VERSION
            ));
        }
        Ok(f.schedules)
    }

    /// 写全部调度（整文件重写——含引擎回写的运行态字段）。
    pub fn save(config_dir: &Path, schedules: &[crate::model::Schedule]) -> Result<(), String> {
        let f = SchedulesFile {
            schema_version: crate::model::SCHED_SCHEMA_VERSION,
            schedules: schedules.to_vec(),
        };
        write_json_pretty(&Self::path(config_dir), &f)
    }
}

// ---------------------------------------------------------------------------
// 载荷库 + 分发服务 + 情报库存储（批次 D——载荷/服务态在 data_root 层
// （操作机工具料，随数据集归档不删）；情报在 <config> 数据文件语义面）
// ---------------------------------------------------------------------------

/// 载荷清单封套。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PayloadManifestFile {
    schema_version: u32,
    items: Vec<crate::model::PayloadEntry>,
}

/// 载荷清单存储（data_root/payloads/manifest.json——引擎写入面：add/remove
/// 臂维护；blob 内容寻址以文件名为真相，清单只存引用与元数据）。
pub struct PayloadStore;

impl PayloadStore {
    /// 读全部载荷（缺席 = 空；损坏 = honest Err——清单静默蒸发 = 引用名
    /// 断链，script/分发全瞎）。
    pub fn load(path: &Path) -> Result<Vec<crate::model::PayloadEntry>, String> {
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("载荷清单读取失败 {}: {e}", path.display()))?;
        let f: PayloadManifestFile = parse_json(&raw)
            .map_err(|e| format!("载荷清单解析失败 {}: {e}（需人工修复）", path.display()))?;
        if f.schema_version != crate::model::PAYLOAD_SCHEMA_VERSION {
            return Err(format!(
                "载荷清单 schema_version={}：本引擎只认 v{}",
                f.schema_version,
                crate::model::PAYLOAD_SCHEMA_VERSION
            ));
        }
        // 逐条校验（BUG-20261216-008：PayloadEntry::validate 文档声名
        // 「装载与写入口共用」但此前装载未消费——手编坏清单静默入册，
        // payload_list 的 sha16 展示切片在最短路径 panic）。与 intel/
        // schedule 装载口同纪律：坏条目诚实拒，不静默装载。
        for e in &f.items {
            e.validate().map_err(|err| {
                format!("载荷清单条目非法（{}）: {err}（需人工修复）", e.payload_id)
            })?;
        }
        Ok(f.items)
    }

    /// 写全部载荷（整文件重写——add/remove 臂互斥在 engine 侧保证）。
    pub fn save(path: &Path, items: &[crate::model::PayloadEntry]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("载荷目录创建失败: {e}"))?;
        }
        let f = PayloadManifestFile {
            schema_version: crate::model::PAYLOAD_SCHEMA_VERSION,
            items: items.to_vec(),
        };
        write_json_pretty(path, &f)
    }
}

/// 分发服务状态存储（data_root/payload_server.json——PayloadServerState
/// 自带 schema_version，直序列化无封套；重启恢复上次启停态）。
pub struct PayloadServerStore;

impl PayloadServerStore {
    pub fn load(path: &Path) -> Result<Option<crate::model::PayloadServerState>, String> {
        if !path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("分发服务状态读取失败 {}: {e}", path.display()))?;
        let s: crate::model::PayloadServerState = parse_json(&raw)
            .map_err(|e| format!("分发服务状态解析失败 {}: {e}（需人工修复）", path.display()))?;
        if s.schema_version != crate::model::PAYLOAD_SERVER_SCHEMA_VERSION {
            return Err(format!(
                "分发服务状态 schema_version={}：本引擎只认 v{}",
                s.schema_version,
                crate::model::PAYLOAD_SERVER_SCHEMA_VERSION
            ));
        }
        Ok(Some(s))
    }

    pub fn save(path: &Path, s: &crate::model::PayloadServerState) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("分发服务状态写入失败: {e}"))?;
        }
        write_json_pretty(path, s)
    }
}

/// 回连监听状态存储（`<data>/cshell.json`——PayloadServerStore 同形态）。
pub struct CsServerStore;

impl CsServerStore {
    pub fn load(path: &Path) -> Result<Option<crate::model::CsServerState>, String> {
        if !path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("回连监听状态读取失败 {}: {e}", path.display()))?;
        let s: crate::model::CsServerState = parse_json(&raw)
            .map_err(|e| format!("回连监听状态解析失败 {}: {e}（需人工修复）", path.display()))?;
        if s.schema_version != crate::model::CS_SERVER_SCHEMA_VERSION {
            return Err(format!(
                "回连监听状态 schema_version={}：本引擎只认 v{}",
                s.schema_version,
                crate::model::CS_SERVER_SCHEMA_VERSION
            ));
        }
        Ok(Some(s))
    }

    pub fn save(path: &Path, s: &crate::model::CsServerState) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("回连监听状态写入失败: {e}"))?;
        }
        write_json_pretty(path, s)
    }
}

/// 情报库封套。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct IntelFile {
    schema_version: u32,
    items: Vec<crate::model::IntelEntry>,
}

/// 情报库存储（<config>/intel.json——数据文件语义：手编热重载同 plans/
/// schedules 口径，mtime 缓存与装载逐条校验在 engine 侧统一）。
pub struct IntelStore;

impl IntelStore {
    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join("intel.json")
    }

    /// 读全部情报（缺席 = 空；损坏 = honest Err——情报库静默回空 = 「指纹
    /// →打法」主干瞎，候选面无人知晓地消失）。
    pub fn load(config_dir: &Path) -> Result<Vec<crate::model::IntelEntry>, String> {
        let path = Self::path(config_dir);
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("情报库读取失败 {}: {e}", path.display()))?;
        let f: IntelFile = parse_json(&raw)
            .map_err(|e| format!("情报库解析失败 {}: {e}（需人工修复）", path.display()))?;
        if f.schema_version != crate::model::INTEL_SCHEMA_VERSION {
            return Err(format!(
                "情报库 schema_version={}：本引擎只认 v{}",
                f.schema_version,
                crate::model::INTEL_SCHEMA_VERSION
            ));
        }
        Ok(f.items)
    }

    pub fn save(config_dir: &Path, items: &[crate::model::IntelEntry]) -> Result<(), String> {
        let f = IntelFile {
            schema_version: crate::model::INTEL_SCHEMA_VERSION,
            items: items.to_vec(),
        };
        write_json_pretty(&Self::path(config_dir), &f)
    }
}

#[cfg(test)]
mod tests;
