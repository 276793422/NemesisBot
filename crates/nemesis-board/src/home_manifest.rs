//! 会话 home 资产总账（manifest 双写，2026-12-01 看板项目会话化批次 3）。
//!
//! 每个看板项目会话 home（`agents/board/{uuid}/home/`）内落两件：
//! - [`MANIFEST_FILE`]（真相源，机器对账）：项目元数据 + A 类自有资产索引
//!   + B 类引用清单 + dossier 导出追加记录；
//! - [`README_FILE`]（人读投影）：从 manifest 渲染，每次 manifest 写成功
//!   后同刷。
//!
//! 与 [`crate::archive`] 的 `project.json`（**项目目录**档案树状态投影，
//! name/status 完整性）是**两个不同物**：本模块管**会话 home** 的资产
//! 总账，位置、职责、消费方都不同。
//!
//! 写入纪律（计划 §六 钦定）：
//! - **只追加/更新，绝不删除历史条目**——引用条目幂等 upsert（`(kind,
//!   key)` 复合键命中 = 更新 location/note 不新增行），dossier 导出按
//!   root 去重追加；
//! - **损坏 fail-closed**：manifest 存在但 JSON 解析失败 = 诚实报错，
//!   绝不静默重建（重建会把历史账抹平——追加纪律对损坏态同样成立）；
//! - README 是**人读投影**：渲染/落盘失败 tracing warn 不反噬真相写入
//!   （manifest 已落盘，投影缺失可由下次写事件自愈）。
//!
//! B 类引用的记账时机是**对账式**（非逐派发点接线）：派发漏斗深在
//! `nemesis-workflow-core`（不依赖 nemesis-agent，拿不到 home 路径），
//! 逐点接线会散且分层违例。引用经 [`reconcile_dispatch_references`]
//! 从 board.db 实态扫出 upsert（幂等，多跑无损），触发点 = 建项目初稿 /
//! dossier 导出（批次 4 同点）/ 未来 dashboard 读面。manifest 带
//! `reconciled_at` 注记诚实标注对账时刻。
//!
//! 分层（计划 §五A）：本模块只做纯 JSON 读写 + 渲染，**不依赖
//! nemesis-agent**——home 路径解析在 bot/web 层完成后传参进来。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// manifest 真相源文件名（home 内）。
pub const MANIFEST_FILE: &str = "manifest.json";
/// 人读投影文件名（home 内）。
pub const README_FILE: &str = "README.md";
/// 当前 schema 版本。
pub const MANIFEST_VERSION: u32 = 1;

/// 项目元数据（manifest.project 段）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HomeProjectMeta {
    /// 项目稳定 id（`board:project:{pid}` 键的 pid 段；项目创建后不可变）。
    pub pid: i64,
    pub name: String,
    /// 项目类型（v30 列，创建后不可变）。
    #[serde(default)]
    pub project_type: String,
    /// 项目目录交付树绝对路径（B 类引用的主条目，冗余自描述——board.db
    /// 是权威，manifest 冗余让 home 单目录自包含可读）。
    #[serde(default)]
    pub directory: Option<String>,
    /// 项目创建时刻（Unix 秒，来自 board.db `projects.created_at`）。
    pub created_at: i64,
    /// 创建来源会话注记（拍板 3：dashboard 管理对话 ≠ 项目过程，对话
    /// 本体不收进 home，只在 manifest 记来源）。None = 来源未记录。
    #[serde(default)]
    pub created_by_session: Option<String>,
}

/// A 类自有资产索引条目（home 内物理收拢的资产约定声明）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OwnAssetEntry {
    /// 资产类词表：`llm`（LLM 轮报文）/ `spill`（工具输出溢出）/
    /// `dossiers`（档案导出，批次 4 启用）。自由字符串——新资产类
    /// 向后兼容。
    pub kind: String,
    /// home 内相对路径（约定即声明：目录可能尚无内容——llm/ 首轮报文
    /// 才出现；声明先行，实存与否不是断言）。
    pub path: String,
    #[serde(default)]
    pub note: String,
}

/// B 类引用条目（指针，不搬运）。幂等键 = `(kind, key)`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReferenceEntry {
    /// 引用类词表（约定）：`project_directory`（交付树）/ `worker_dispatch`
    /// （worker 端报文，key=task_id、location=节点 id）/ `turn_wal` /
    /// `usage_ledger` / `handoff` / `delivery_quarantine`。自由字符串。
    pub kind: String,
    /// 引用主键（task_id / 记账键 / 查询键等，类内唯一）。
    pub key: String,
    /// 位置指针（路径 / 节点 id）。None = 纯查询键引用。
    #[serde(default)]
    pub location: Option<String>,
    /// 人读注记（对账时刷新——如 dispatch 实态）。
    #[serde(default)]
    pub note: Option<String>,
    /// 条目记录/最近更新时刻（RFC3339）。
    pub recorded_at: String,
}

/// dossier 导出追加记录（每次导出一行，按 root 去重）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DossierExportEntry {
    /// 导出目录（home/dossiers/<ts>/ 或 --out 指定路径）。
    pub root: String,
    /// 收录口径：`whole_project` / `dispatch_anchored`（单树）。
    pub scope: String,
    /// 导出时刻（RFC3339）。
    pub exported_at: String,
}

/// manifest 真相源（home/manifest.json 的 serde 形态）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HomeManifest {
    pub version: u32,
    pub project: HomeProjectMeta,
    /// A 类自有资产索引（约定声明）。
    #[serde(default)]
    pub own_assets: Vec<OwnAssetEntry>,
    /// B 类引用清单（幂等 upsert，只增不删）。
    #[serde(default)]
    pub references: Vec<ReferenceEntry>,
    /// dossier 导出追加记录。
    #[serde(default)]
    pub dossier_exports: Vec<DossierExportEntry>,
    /// 最近一次 dispatch 实态对账时刻（RFC3339；None = 尚未对账）。
    #[serde(default)]
    pub reconciled_at: Option<String>,
}

/// A 类约定声明的内置初稿（init 写入；后续 init 幂等拒绝不覆盖）。
fn builtin_own_assets() -> Vec<OwnAssetEntry> {
    vec![
        OwnAssetEntry {
            kind: "llm".into(),
            path: "llm/".into(),
            note: "LLM 轮报文（执行/评审/master 轮按归因键收拢，分轮目录）".into(),
        },
        OwnAssetEntry {
            kind: "spill".into(),
            path: "spill/".into(),
            note: "工具输出溢出（≥65536 字符落盘 + locator，按会话键分子目录）".into(),
        },
        OwnAssetEntry {
            kind: "dossiers".into(),
            path: "dossiers/".into(),
            note: "档案导出（每次导出一个自包含目录；批次 4 起）".into(),
        },
    ]
}

pub fn manifest_path(home: &Path) -> PathBuf {
    home.join(MANIFEST_FILE)
}

pub fn readme_path(home: &Path) -> PathBuf {
    home.join(README_FILE)
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

/// 读 manifest。`Ok(None)` = 缺席（fresh 语义，初稿写点用）；`Err` =
/// 存在但损坏/不可读（**fail-closed**——调用方不得静默重建覆盖）。
pub fn read_home_manifest(home: &Path) -> Result<Option<HomeManifest>, String> {
    let path = manifest_path(home);
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("manifest 读取失败（{}）: {e}", path.display()))?;
    let manifest: HomeManifest = serde_json::from_str(&raw).map_err(|e| {
        format!(
            "manifest 损坏（{}），fail-closed 拒绝静默重建: {e}",
            path.display()
        )
    })?;
    Ok(Some(manifest))
}

/// 幂等 upsert B 类引用条目：`(kind, key)` 命中 = 更新 location/note/
/// recorded_at（不新增行、不删除既有行）；未命中 = 追加。
fn upsert_reference(manifest: &mut HomeManifest, entry: ReferenceEntry) {
    if let Some(existing) = manifest
        .references
        .iter_mut()
        .find(|r| r.kind == entry.kind && r.key == entry.key)
    {
        existing.location = entry.location;
        existing.note = entry.note;
        existing.recorded_at = entry.recorded_at;
    } else {
        manifest.references.push(entry);
    }
}

/// manifest 写回（原子写）+ README 投影同刷。README 失败 = warn 不反噬
/// （真相已落盘，投影可由下次写事件自愈）。
fn write_manifest_with_readme(home: &Path, manifest: &HomeManifest) -> Result<(), String> {
    let raw =
        serde_json::to_string_pretty(manifest).map_err(|e| format!("manifest 序列化失败: {e}"))?;
    nemesis_utils::file::write_file_atomic(
        &manifest_path(home).to_string_lossy(),
        raw.as_bytes(),
        0o644,
    )
    .map_err(|e| format!("manifest 落盘失败: {e}"))?;
    let readme = render_readme(manifest);
    if let Err(e) = std::fs::write(readme_path(home), readme.as_bytes()) {
        tracing::warn!(
            "[BoardHomeManifest] README 投影刷新失败（{}）: {e}（真相 manifest 已落盘，投影由下次写事件自愈）",
            readme_path(home).display()
        );
    }
    Ok(())
}

/// 初稿写入（建项目物化后调用一次）。已存在（含损坏）= `Err` 拒绝覆盖
/// （损坏态由人工/对账修复，机器绝不静默重建抹平历史）。
///
/// 初稿内容：项目元数据 + A 类约定声明三件（llm/spill/dossiers）。
/// directory 引用与 dispatch 实态对账由调用方随后调
/// [`record_reference`] / [`reconcile_dispatch_references`] 补齐。
pub fn init_home_manifest(home: &Path, project: HomeProjectMeta) -> Result<(), String> {
    if read_home_manifest(home)?.is_some() {
        return Err(format!(
            "manifest 已存在（{}），拒绝初稿覆盖（幂等纪律）",
            manifest_path(home).display()
        ));
    }
    let manifest = HomeManifest {
        version: MANIFEST_VERSION,
        project,
        own_assets: builtin_own_assets(),
        references: Vec::new(),
        dossier_exports: Vec::new(),
        reconciled_at: None,
    };
    write_manifest_with_readme(home, &manifest)
}

/// 记录/更新一条 B 类引用。manifest 缺席 = `Err`（先 init——缺席说明
/// 初稿漏接，lenient 自建会掩盖漏接）；损坏 = `Err`（fail-closed）。
pub fn record_reference(home: &Path, entry: ReferenceEntry) -> Result<(), String> {
    let mut manifest = match read_home_manifest(home)? {
        Some(m) => m,
        None => {
            return Err(format!(
                "manifest 缺席（{}）——先 init_home_manifest 再记引用",
                manifest_path(home).display()
            ));
        }
    };
    let entry = ReferenceEntry {
        recorded_at: now_rfc3339(),
        ..entry
    };
    upsert_reference(&mut manifest, entry);
    write_manifest_with_readme(home, &manifest)
}

/// 追加一条 dossier 导出记录（按 root 去重——同目录重复导出只记一行）。
pub fn record_dossier_export(home: &Path, mut entry: DossierExportEntry) -> Result<(), String> {
    let mut manifest = match read_home_manifest(home)? {
        Some(m) => m,
        None => {
            return Err(format!(
                "manifest 缺席（{}）——先 init_home_manifest 再记导出",
                manifest_path(home).display()
            ));
        }
    };
    entry.exported_at = now_rfc3339();
    if manifest
        .dossier_exports
        .iter()
        .any(|e| e.root == entry.root)
    {
        return Ok(());
    }
    manifest.dossier_exports.push(entry);
    write_manifest_with_readme(home, &manifest)
}

/// dispatch 实态对账：扫该项目全部单据的派发行，upsert
/// `worker_dispatch` 引用（key=task_id、location=节点 id、note=单号+实态）
/// 加 `project_directory` 主引用（项目绑定了目录时）。幂等——重复对账
/// 只刷新 note/recorded_at，不新增重复行。返回对账后的引用总条数。
pub fn reconcile_dispatch_references(
    home: &Path,
    store: &crate::store::BoardStore,
    project_id: i64,
) -> Result<usize, String> {
    let mut manifest = match read_home_manifest(home)? {
        Some(m) => m,
        None => {
            return Err(format!(
                "manifest 缺席（{}）——先 init_home_manifest 再对账",
                manifest_path(home).display()
            ));
        }
    };
    let now = now_rfc3339();
    // 项目名对账刷新：ProjectPatch.name 是 manifest 元数据中唯一可变字段
    // （project_type 值域不可变、directory 无修改入口、created_at/
    // created_by_session 不可变）——对账点顺带刷新展示投影，防改名后
    // manifest/README 停留旧名。lenient：项目行读失败 = 保留旧名继续
    // 对账（名字是展示投影，board.db 是权威）。
    if let Ok(p) = store.get_project(project_id)
        && !p.name.trim().is_empty()
        && manifest.project.name != p.name
    {
        manifest.project.name = p.name;
    }
    // 主引用：项目目录（board.db 权威，manifest 冗余自描述）。
    // clone 脱借用（upsert 需要 &mut manifest）。
    let directory = manifest.project.directory.clone().filter(|s| !s.is_empty());
    if let Some(dir) = directory {
        let pid_key = manifest.project.pid.to_string();
        upsert_reference(
            &mut manifest,
            ReferenceEntry {
                kind: "project_directory".into(),
                key: pid_key,
                location: Some(dir),
                note: Some("项目目录交付树（product/records/timeline/docs/.git）".into()),
                recorded_at: now.clone(),
            },
        );
    }
    // dispatch 实态：按项目列单 → 逐单派发行。
    let filter = crate::models::IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    };
    let issues = store.list_issues(&filter)?;
    for issue in &issues {
        let rows = store.list_dispatches(issue.id)?;
        for row in rows {
            upsert_reference(
                &mut manifest,
                ReferenceEntry {
                    kind: "worker_dispatch".into(),
                    key: row.task_id.clone(),
                    location: Some(row.worker_id.clone()),
                    note: Some(format!(
                        "issue {}（{}）派发实态 {}",
                        issue.number, issue.title, row.state
                    )),
                    recorded_at: now.clone(),
                },
            );
        }
    }
    manifest.reconciled_at = Some(now);
    write_manifest_with_readme(home, &manifest)?;
    Ok(manifest.references.len())
}

/// 人读投影渲染（README.md）。结构固定分节：项目卡 / 自有资产 / 引用 /
/// 档案导出 / 对账时刻。渲染是纯函数（同 manifest 同字节）。
pub fn render_readme(m: &HomeManifest) -> String {
    // BUG-20261230-025：记录行只折行不转义——项目名 / 引用键 / 注记（内嵌
    // issue 标题）与代码跨度内字段（目录 / 节点 id / 来源会话）来自用户与
    // 对端节点，换行会把记录行拆成正文行；代码跨度内 `\|` 不被还原。
    let line = |s: &str| nemesis_utils::sanitize::md_single_line(s);
    let p = &m.project;
    let name = line(&p.name);
    let mut out = String::new();
    out.push_str(&format!("# 看板项目会话资产：{name}\n\n"));
    out.push_str(&format!(
        "- 项目：{name}（pid={}，类型：{}）\n",
        p.pid, p.project_type
    ));
    out.push_str(&format!(
        "- 会话键：`board:project:{}`（本项目全部过程资产收拢于本目录）\n",
        p.pid
    ));
    if let Some(dir) = p.directory.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!("- 项目目录（交付树）：`{}`\n", line(dir)));
    }
    if let Some(src) = p.created_by_session.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "- 创建来源会话：`{}`（对话本体不收拢，仅记来源）\n",
            line(src)
        ));
    }
    out.push_str("\n## 自有资产（物理收拢）\n\n");
    for a in &m.own_assets {
        out.push_str(&format!("- `{}` — {}（{}）\n", a.path, a.kind, a.note));
    }
    out.push_str("\n## 外部引用（指针，不搬运）\n\n");
    if m.references.is_empty() {
        out.push_str("（尚无——派发/导出发生后由对账补齐）\n");
    } else {
        for r in &m.references {
            let loc = r
                .location
                .as_deref()
                .map(|l| format!(" @ `{}`", line(l)))
                .unwrap_or_default();
            let note = r
                .note
                .as_deref()
                .map(|n| format!("—— {}", line(n)))
                .unwrap_or_default();
            out.push_str(&format!("- [{}] {}{loc}{note}\n", r.kind, line(&r.key)));
        }
    }
    if !m.dossier_exports.is_empty() {
        out.push_str("\n## 档案导出记录\n\n");
        for e in &m.dossier_exports {
            out.push_str(&format!(
                "- `{}`（{}，{}）\n",
                line(&e.root),
                e.scope,
                e.exported_at
            ));
        }
    }
    if let Some(ts) = m.reconciled_at.as_deref() {
        out.push_str(&format!("\n最近对账：{ts}\n"));
    }
    out
}

#[cfg(test)]
mod tests;
