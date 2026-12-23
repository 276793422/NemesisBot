//! SecurityPlugin 构造的统一定义（devtool-upgrade）。
//!
//! 原本内联在 `commands/gateway.rs` Step 9b/9c 的整段装配逻辑原样抽出，
//! 供 `gateway` 与 headless `run` 两个入口共用——headless 也必须吃到与
//! gateway 完全一致的 9 层安全（安全 8 层 + scanner 链），不允许「无端口
//! 形态悄悄降级」。
//!
//! 职责（与原 gateway 注释一致）：
//! 1. 读 `config.security.json`（raw JSON）：DLP 层配置 + 其余 layer 开关
//!    （构造期是唯一生效路径）+ audit_chain 开关与路径。
//! 2. `SecurityPlugin::new` → `load_security_rules`（ABAC 规则）→
//!    `init_audit_log_file`。
//! 3. Step 9c：scanner 链从 `config.scanner.json` 初始化。
//!
//! 测试：`commands/gateway/tests.rs` 的 load_security_rules /
//! apply_security_layer_switches / load_scanner_full_config 系列继续以
//! `crate::security::security_setup::` 全路径覆盖这些函数（随代码同源验证）。

// use 语句随 security feature 走——feature off 时只剩空桩，模块级 use
// 会变成 unused import warning（no-default-features 编译门干净）。
#[cfg(feature = "security")]
use std::sync::Arc;

#[cfg(feature = "security")]
use tracing::{info, warn};

#[cfg(feature = "security")]
use crate::common;

/// 平台出厂安全模板选择（ensure_security_config 与出厂 deny 降档迁移
/// 共用单一真相源——两处各自 if/else 会漂移）。
#[cfg(feature = "security")]
fn platform_security_template() -> &'static str {
    if cfg!(target_os = "windows") {
        crate::CONFIG_SECURITY_WINDOWS
    } else if cfg!(target_os = "macos") {
        crate::CONFIG_SECURITY_DARWIN
    } else if cfg!(target_os = "linux") {
        crate::CONFIG_SECURITY_LINUX
    } else {
        crate::CONFIG_SECURITY_OTHER
    }
}

/// `config.security.json` 缺失自愈（真机 Linux 事故根修）：
/// 文件缺失时从编译期内嵌平台模板落一份到 `<home>/config/`（只在不存在时
/// 落，**绝不覆盖已有文件**），返回配置路径。
///
/// 根因链：文件缺失 → `load_security_rules` 只打 info 静默返回 → ABAC
/// 规则空 + default_action 未设 → 审计器全拒——节点侧不可见，master 侧
/// 只见派发失败。自愈后 fresh onboard/手工解包的节点开箱即有可用安全配置。
///
/// 诚实边界：eval_worker 的观测型 plugin（`enabled=false`，不读配置文件）
/// 无此失败面，不共用本函数——两者语义不同构，强行抽公共函数是错误抽象。
#[cfg(feature = "security")]
pub(crate) fn ensure_security_config(home: &std::path::Path) -> std::path::PathBuf {
    let path = common::security_config_path(home);
    if path.exists() {
        return path;
    }
    let template: &str = platform_security_template();
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        warn!(
            "[Security] 配置缺失自愈失败：无法创建 {}: {}（按缺失继续，安全规则为空）",
            parent.display(),
            e
        );
        return path;
    }
    // 原子写（write_file_atomic）：自愈触发条件是「文件不存在」——裸写
    // 半截的模板文件存在即挡住下次自愈，安全规则静默空载（读侧只有 warn）。
    match nemesis_utils::file::write_file_atomic(
        &path.to_string_lossy(),
        template.as_bytes(),
        0o644,
    ) {
        Ok(()) => warn!(
            "[Security] {} 不存在：已从内嵌平台模板自动生成（F3 缺失自愈；如需自定义请编辑该文件）",
            path.display()
        ),
        Err(e) => warn!(
            "[Security] 配置缺失自愈失败：写入 {}: {}（按缺失继续，安全规则为空）",
            path.display(),
            e
        ),
    }
    path
}

// ── 出厂 deny 规则降档 ask（2026-12-04 拦截处置闭环批1）──────────────

/// 迁移标记键（顶层）：出厂 deny→ask 降档已执行。在场 = 永不再动
/// （迁移后用户显式改回 deny 受尊重）。typed 镜像字段在 nemesis-config
/// `SecurityConfig::factory_deny_demoted_to_ask`——typed 字段必须存在，
/// 否则 Dashboard 安全设置页一次 typed round-trip 保存即抹键
/// （audit_chain_enabled 同族删键 bug），下次启动迁移重跑会翻转用户
/// 显式改回的 deny。
#[cfg(feature = "security")]
const FACTORY_DENY_DEMOTION_MARKER: &str = "factory_deny_demoted_to_ask";

/// 收集 `*_rules` 顶层段下全部规则条目的 (段路径, pattern) 指纹。
/// 段路径 = `<顶层键>.<子键>`（如 `process_rules.exec`）；条目形态
/// `{pattern, action}`，无 pattern 的条目跳过。模板与存量文件同构遍历。
#[cfg(feature = "security")]
fn collect_rule_fingerprints(
    value: &serde_json::Value,
    out: &mut std::collections::HashSet<(String, String)>,
) {
    let Some(obj) = value.as_object() else {
        return;
    };
    for (top, section) in obj {
        if !top.ends_with("_rules") {
            continue;
        }
        let Some(sec_obj) = section.as_object() else {
            continue;
        };
        for (sub, entries) in sec_obj {
            let Some(arr) = entries.as_array() else {
                continue;
            };
            for entry in arr {
                if let Some(p) = entry.get("pattern").and_then(|v| v.as_str()) {
                    out.insert((format!("{top}.{sub}"), p.to_string()));
                }
            }
        }
    }
}

/// 翻档：指纹命中且现值 action=="deny" 的条目 → "ask"。返回翻档条数。
/// 用户自写规则（pattern 不在指纹集）与用户已改的非 deny 值永不动。
#[cfg(feature = "security")]
fn demote_factory_deny_entries(
    value: &mut serde_json::Value,
    fingerprints: &std::collections::HashSet<(String, String)>,
) -> usize {
    let mut changed = 0usize;
    let Some(obj) = value.as_object_mut() else {
        return 0;
    };
    for (top, section) in obj.iter_mut() {
        if !top.ends_with("_rules") {
            continue;
        }
        let Some(sec_obj) = section.as_object_mut() else {
            continue;
        };
        for (sub, entries) in sec_obj.iter_mut() {
            let Some(arr) = entries.as_array_mut() else {
                continue;
            };
            let section_path = format!("{top}.{sub}");
            for entry in arr.iter_mut() {
                let hit = entry
                    .get("pattern")
                    .and_then(|v| v.as_str())
                    .map(|p| fingerprints.contains(&(section_path.clone(), p.to_string())))
                    .unwrap_or(false);
                if hit && entry.get("action").and_then(|v| v.as_str()) == Some("deny") {
                    if let Some(action) = entry.get_mut("action") {
                        *action = serde_json::Value::String("ask".to_string());
                    }
                    changed += 1;
                }
            }
        }
    }
    changed
}

/// 存量 `config.security.json` 一次性惰性迁移：出厂模板的 deny 规则
/// 降档为 ask。旧出厂模板把防呆底线词表写成 `deny` 硬拦——deny 是
/// 结构性射程外（审批卡/无人值守 allow_all/免打扰都够不到），无人值守
/// 看板会话被出厂词表硬墙撞停（board-uat3 红字风暴根因之一）。出厂
/// 规则定位 = 防呆底线，非用户意志：新模板已全部 ask，本迁移把存量
/// 文件按平台模板指纹集对齐。
///
/// 语义（`template` 注入以便测试，生产传平台内嵌模板）：
/// - 指纹集 = 模板全部 (rules 段, pattern) 对；只翻「指纹命中 &&
///   现值 deny」的条目 → ask。
/// - 标记键在场 = 直接跳过（用户显式改回 deny 受尊重）。
/// - changed>0 才写盘：`.bak` 保存原字节 + write_file_atomic 写回 +
///   打标记 + warn。changed==0 零写盘零标记（fresh 模板天然全 ask，
///   每次启动重扫是幂等空操作）。
/// - 文件读失败/解析失败/模板损坏 = 诚实跳过不动盘（迁移永不制造
///   新故障面）。
#[cfg(feature = "security")]
pub(crate) fn migrate_factory_deny_rules_to_ask(path: &std::path::Path, template: &str) -> bool {
    let Ok(template_v) = serde_json::from_str::<serde_json::Value>(template) else {
        warn!("[Security] 出厂 deny 降档迁移：内嵌模板解析失败（不应发生），跳过");
        return false;
    };
    let mut fingerprints = std::collections::HashSet::new();
    collect_rule_fingerprints(&template_v, &mut fingerprints);

    let raw = match nemesis_utils::fsutil::read_config_string(path) {
        Ok(s) => s,
        Err(e) => {
            warn!(
                "[Security] 出厂 deny 降档迁移：读取 {} 失败（{}），跳过",
                path.display(),
                e
            );
            return false;
        }
    };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        // 损坏文件不动（读侧 load_security_rules 会对同一文件 loud warn，
        // 迁移不重复报障面）。
        return false;
    };
    if v.get(FACTORY_DENY_DEMOTION_MARKER)
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
    {
        return false;
    }
    let changed = demote_factory_deny_entries(&mut v, &fingerprints);
    if changed == 0 {
        return false;
    }
    v[FACTORY_DENY_DEMOTION_MARKER] = serde_json::Value::Bool(true);
    let pretty = match serde_json::to_string_pretty(&v) {
        Ok(s) => s,
        Err(_) => return false,
    };
    // .bak 保存迁移前的原字节（原样，非 pretty 重排）——用户回查/人工
    // 恢复的唯一依据。
    let mut bak_path = path.as_os_str().to_os_string();
    bak_path.push(".bak");
    let bak_path = std::path::PathBuf::from(bak_path);
    if let Err(e) = std::fs::write(&bak_path, raw.as_bytes()) {
        // 备份失败 = 不迁移（宁可保持旧 deny 也不裸写）。
        warn!(
            "[Security] 出厂 deny 降档迁移：备份 {} 失败（{}），本次不迁移",
            bak_path.display(),
            e
        );
        return false;
    }
    match nemesis_utils::file::write_file_atomic(&path.to_string_lossy(), pretty.as_bytes(), 0o644)
    {
        Ok(()) => warn!(
            "[Security] 出厂 deny 规则降档：{} 条 deny → ask（原文件备份至 {}）。\
             出厂规则是防呆底线不是硬墙——审批卡/无人值守自动批准接管；\
             如需恢复硬拦请显式编辑该文件（迁移不会重复执行）",
            changed,
            bak_path.display()
        ),
        Err(e) => {
            warn!(
                "[Security] 出厂 deny 降档迁移：写回 {} 失败（{}）；备份保留在 {}",
                path.display(),
                e,
                bak_path.display()
            );
            return false;
        }
    }
    true
}

/// 生产入口：平台模板选择 + 存量文件在场才跑（fresh 部署由
/// ensure_security_config 落的新模板天然全 ask，无扫描必要）。
#[cfg(feature = "security")]
pub(crate) fn run_factory_deny_demotion_migration(home: &std::path::Path) {
    let path = common::security_config_path(home);
    if !path.exists() {
        return;
    }
    migrate_factory_deny_rules_to_ask(&path, platform_security_template());
}

/// 审计链家族文件收集（主文件 `audit_chain.jsonl` + `_segNNNN` 轮转段，
/// 与 integrity.rs load_segments 同款家族口径）：返回排序后的路径列表。
/// 枚举不可信（打开失败 / 中途 Err）= `Err` 上抛（BUG-20261223-047——
/// 截断清单会漏轮转段：新链缺段、残留清点假空，调用方各自保守处置）。
#[cfg(feature = "security")]
fn audit_chain_family_files(old_dir: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    audit_chain_family_files_in(std::fs::read_dir(old_dir)?)
}

/// 上者的条目流注入核（BUG-20261223-047 回归锁经故障拼接——std ReadDir
/// 两平台均无真 OS 确定性中途失败触发形态）。
#[cfg(feature = "security")]
fn audit_chain_family_files_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    for en in entries {
        let en = en?;
        let p = en.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // 目录不是链文件（rename 进链位=下游读不了的假段）；BUG-20261223-047
        if p.is_file()
            && (name == "audit_chain.jsonl"
                || (name.starts_with("audit_chain") && name.contains("_seg")))
        {
            files.push(p);
        }
    }
    files.sort();
    Ok(files)
}

/// BUG-6（2026-11-25 远程 home 取证）一次性迁移：Merkle 审计链整族从
/// `logs/security_logs/` 搬到 workspace 顶层 `security_chain/`（与 logs
/// 域分离——logs 级删除/清扫/故障波及不再触链）。
///
/// 语义：新位置无主链文件 && 旧位置有主链文件 → 搬（主文件 +
/// `_segNNNN` 轮转段逐个 rename，同 workspace 同卷 rename 原子，段名
/// 不变 = 链连续性保持）；新位置已有主链（已迁移/已建新链）或旧位置
/// 无主链（新装/旧链已被清）→ 无事可做。中途 rename 失败（磁盘故障面
/// ——正是 BUG-6 场景）：诚实 WARN 已搬/未搬明细，剩余文件保留旧位置
/// 不删不动（链文件绝不静默丢弃），新位置以已搬文件继续。
///
/// 复查补强（2026-11-26）：「新主链已在场」分支若旧目录仍残留本族文件
/// = 曾发生部分迁移失败（rename 中途断）。不自动搬运（残余段属旧链系，
/// 混合进新链 = 合并出损坏链），但每次启动 WARN 残留明细——防「部分
/// 迁移失败的滞留段」静默消失于链面、无人知晓。
#[cfg(feature = "security")]
fn migrate_audit_chain_to_security_chain(workspace: &std::path::Path) {
    let new_dir = nemesis_path::resolve_security_chain_dir_in_workspace(workspace);
    let old_dir = nemesis_path::resolve_audit_log_dir_in_workspace(workspace);
    let new_main = new_dir.join("audit_chain.jsonl");
    let old_main = old_dir.join("audit_chain.jsonl");
    if new_main.exists() {
        let leftover = match audit_chain_family_files(&old_dir) {
            Ok(l) => l,
            Err(e) => {
                warn!(
                    "[Security] audit chain migration: 旧目录 {} 残留清点失败: {}——无法确认是否残留本族文件，保守不动作（下次启动重查；BUG-20261223-047）",
                    old_dir.display(),
                    e
                );
                return;
            }
        };
        if !leftover.is_empty() {
            let names: Vec<String> = leftover
                .iter()
                .take(5)
                .map(|p| p.display().to_string())
                .collect();
            warn!(
                "[Security] audit chain migration: 新主链已在场，但旧目录 {} 残留 {} 个本族文件未迁移（此前部分迁移曾失败？）——防跨链系合并不自动搬运，可人工回查/搬迁（前 5: {}）",
                old_dir.display(),
                leftover.len(),
                names.join(", ")
            );
        }
        return;
    }
    if !old_main.exists() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&new_dir) {
        warn!(
            "[Security] audit chain migration: 创建 {} 失败: {}（保留旧位置链不动）",
            new_dir.display(),
            e
        );
        return;
    }
    let files = match audit_chain_family_files(&old_dir) {
        Ok(f) => f,
        Err(e) => {
            warn!(
                "[Security] audit chain migration: 枚举 {} 失败: {}（保留旧位置链不动，下次启动重试——BUG-20261223-047：截断清单照常搬运会让新链缺轮转段）",
                old_dir.display(),
                e
            );
            return;
        }
    };
    if files.is_empty() {
        // old_main.exists() 已为真而空表 = 存在性检查与枚举间的竞态（文件
        // 恰被清走）——保守不动作，下次启动按新状态重判。
        warn!(
            "[Security] audit chain migration: {} 列出空表但主链检查在场（竞态？）——保守不动作",
            old_dir.display()
        );
        return;
    }
    let mut moved = 0usize;
    for src in files {
        let dest = new_dir.join(src.file_name().unwrap_or_default());
        match std::fs::rename(&src, &dest) {
            Ok(()) => moved += 1,
            Err(e) => {
                warn!(
                    "[Security] audit chain migration: {} → {} 失败: {}；已搬 {} 个文件，剩余保留在旧位置（取证可回查，可人工搬迁）",
                    src.display(),
                    dest.display(),
                    e,
                    moved
                );
                return;
            }
        }
    }
    if moved > 0 {
        info!(
            "[Security] audit chain migrated: {} → {}（{} 个文件，链连续性保持；BUG-6 存储独立化）",
            old_dir.display(),
            new_dir.display(),
            moved
        );
    }
}

/// 读 `<home>/config.json` raw JSON（读失败/解析失败 = None——resolver
/// 按「缺席」语义 fail-open，与读盘失败的既有现状一致）。off 档 loop 级
/// 裁决与围栏档位联动的共享读盘入口（loop 构造期一次性成本，无热路径）。
pub(crate) fn read_home_config_raw(home: &std::path::Path) -> Option<serde_json::Value> {
    nemesis_utils::fsutil::read_config_string(home.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

/// Build the SecurityPlugin exactly as the gateway's Step 9b + 9c: layer
/// switches + DLP config from `config.security.json`, ABAC rules, audit log
/// file, scanner chain from `config.scanner.json`.
///
/// 主闸裁决单一真相源（off 档批 2026-12-02）：内部读 `<home>/config.json`
/// raw 走 [`nemesis_config::resolve_security_enabled_raw`]——`security.level=off`
/// 恒关（`enabled` 键不参与裁决：typed bool 无 skip_serializing_if，任何
/// typed 整档落盘都会物化 true，off 若依赖「键缺席才生效」会被静默顶掉
/// ——显式键优先纪律的唯一明文例外）；非 off 档显式键照读、缺席 true。
/// 测试需要显式注入主闸时用 [`build_security_plugin_with`]。
#[cfg(feature = "security")]
pub(crate) async fn build_security_plugin(
    home: &std::path::Path,
) -> Option<Arc<nemesis_security::pipeline::SecurityPlugin>> {
    let security_enabled =
        nemesis_config::resolve_security_enabled_raw(read_home_config_raw(home).as_ref());
    build_security_plugin_with(home, security_enabled).await
}

/// 显式主闸注入形态（测试用）：生产入口 [`build_security_plugin`] 内部
/// 解析后落到这里；`security_enabled=false`（或 `security` feature 编译掉）
/// 返回 `None`，与 gateway 原禁用臂同语义。
#[cfg(feature = "security")]
pub(crate) async fn build_security_plugin_with(
    home: &std::path::Path,
    security_enabled: bool,
) -> Option<Arc<nemesis_security::pipeline::SecurityPlugin>> {
    // 静态加密装配（#59，W3 批二）：在主闸裁决**之前**——它有独立的
    // 显式开关（security.storage_encryption.enabled），不受 security.level/
    // enabled 管辖（off 档是管线语义；落盘加密是独立的用户意志）。DEK
    // provision + provider 注册在安全插件构造前完成，链/日志首笔写入
    // 即走信封。compliance 闸（批 0 编译裁剪）：storage_enc_setup 模块
    // security × compliance 双闸——security-only 下 utils 侧为 no-op
    // stub，无需装配。
    #[cfg(all(feature = "security", feature = "compliance"))]
    crate::security::storage_enc_setup::setup(home);
    if !security_enabled {
        info!("[Security] plugin disabled by configuration");
        return None;
    }

    // Read audit_chain_enabled from `config.security.json`. The file is read
    // raw (since rules are loaded from it dynamically in `load_security_rules`);
    // we read it once more here to avoid reordering init (the SecurityPlugin
    // must be constructed before rules can be loaded onto it).
    let mut security_config = nemesis_security::pipeline::SecurityPluginConfig::default();
    // 缺失自愈：不存在则先落平台模板（绝不覆盖已有文件），后续读取/
    // 规则加载拿到的都是同一份刚落盘的配置。
    let sec_config_path = ensure_security_config(home);
    // 出厂 deny 降档一次性迁移（批1）：存量文件里出厂模板指纹的 deny
    // 条目翻 ask（标记键防重复；用户自写规则不动）。必须在 raw 读之前
    // ——迁移后的内容才是本轮装配消费的真相。
    run_factory_deny_demotion_migration(home);
    // Read config.security.json once; pull both audit_chain and the DLP
    // layer config from it. Previously the plugin was built from default()
    // and the DLP layer config (`layers.dlp`) was never read anywhere — so
    // the engine always ran every rule with action=block, with no way to
    // configure a rule whitelist or low-confidence / inbound actions.
    let sec_json: Option<serde_json::Value> = if sec_config_path.exists() {
        nemesis_utils::fsutil::read_config_string(&sec_config_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
    } else {
        None
    };
    if let Some(ref v) = sec_json {
        apply_dlp_config(v, &mut security_config);
        // 其余 layer 开关（injection/command_guard/credential/ssrf）：
        // 构造期是唯一生效路径（reload 只打日志不重建 layer）。
        apply_security_layer_switches(v, &mut security_config);
        // pre-exec 扫描开关 + 敏感读扩展名单（BUG-20261202-027：抽公共
        // 函数与校准同源——判定面构造期键，校准漏接会把名单命中报成
        // allow（假 FN）/扫描器开关失真（假 FP））。
        apply_preexec_scan_enabled(v, &mut security_config);
        apply_sensitive_read_names(v, &mut security_config);
    }
    let audit_chain_enabled = sec_json
        .as_ref()
        .and_then(|v| v.get("audit_chain_enabled"))
        .and_then(|f| f.as_bool())
        .unwrap_or(false);
    // BUG-6（2026-11-25 远程 home 取证）一次性迁移：链落盘从
    // `logs/security_logs/`（与普通日志同目录同权限——logs 级删除/
    // 清扫/故障波及会让审计链陪葬，本案破坏波中链与行为记录同灭）
    // 迁 workspace 顶层 `security_chain/`。整族搬迁（主文件 + 轮转
    // 段），链连续性保持。
    // 迁移**无条件**执行（复查 2026-11-26，原在 audit_chain_enabled 块
    // 内）：读方与锚路径无条件指向新位置，关链升级部署的旧链历史也要
    // 搬到位（迁移是幂等 rename，无副作用面）。
    let workspace = common::workspace_path(home);
    migrate_audit_chain_to_security_chain(&workspace);
    if audit_chain_enabled {
        security_config.audit_chain_enabled = true;
        let chain_path = nemesis_path::resolve_audit_chain_path_in_workspace(&workspace)
            .to_string_lossy()
            .to_string();
        // 链头外置锚（BUG-6 检测面）：链尾 hash 落 config/（与链目录
        // 不同故障域）——链被整链清除/截断后锚仍在，回载对账可检测。
        security_config.audit_chain_anchor_path = Some(
            nemesis_path::resolve_audit_chain_anchor_path_in_workspace(&workspace)
                .to_string_lossy()
                .to_string(),
        );
        // 审计链目录显式自建（复核）：security_logs 目录此前的
        // 唯一创建点是 init_audit_log_file——`audit_log_file_enabled=false`
        // + `audit_chain_enabled=true` 组合下链 append 会因目录缺失静默丢
        // 事件（integrity.rs 写入是 `let _ =`）。两者开关独立，目录供给也
        // 必须独立。
        if let Some(parent) = std::path::Path::new(&chain_path).parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            warn!(
                "[Security] Failed to create audit chain directory {}: {}",
                parent.display(),
                e
            );
        }
        security_config.audit_chain_path = Some(chain_path.clone());
        info!("[Security] Audit chain enabled at {}", chain_path);
    }
    // CFG-05（死键接线）：审批卡超时 + 放行事件日志开关。
    // 两键此前在模板/typed 声明但从未被 runtime 读取（恒 Default），
    // 属假姿态。缺键 = Default（300s / true），旧行为不变。
    if let Some(t) = sec_json
        .as_ref()
        .and_then(|v| v.get("approval_timeout_seconds"))
        .and_then(|x| x.as_u64())
    {
        // 0 值守卫（复核）：接线前该键是死键写 0 无害；接线后
        // 0 直通审批等待 = 所有审批卡秒超时自动拒绝（功能坏死）。拒绝
        // 0 值并保持默认 300——「永不超时」语义将来要支持时须全链路
        // （IM/审批卡/桌面弹窗）统一，届时显式实现。
        if t == 0 {
            warn!(
                "[Security] approval_timeout_seconds=0 is invalid (would auto-deny every approval instantly); keeping default 300s"
            );
        } else {
            security_config.approval_timeout_secs = t;
            info!("[Security] approval_timeout_secs: {}", t);
        }
    }
    if let Some(b) = sec_json
        .as_ref()
        .and_then(|v| v.get("log_all_operations"))
        .and_then(|x| x.as_bool())
    {
        security_config.log_all_operations = b;
        info!("[Security] log_all_operations: {}", b);
    }
    // pre-exec 脚本内容扫描开关（默认开）。独立键 +
    // security.enabled 主闸兼容（主闸关 = 全管线短路）。构造期消费
    // （关 = 扫描器不装配）；命中走升级审批卡而非硬拦，见 preexec 模块。
    // （BUG-20261202-027：读取逻辑迁往 apply_preexec_scan_enabled，见上。）
    // 敏感读名单扩展项（2026-11-20 批 4）：顶层键 `sensitive_read_names`
    // （字符串数组）。与内置指令文件族（AGENT.md/CLAUDE.md 等，见
    // nemesis-security sensitive_read 模块）合并去重；命中 FileRead →
    // force_approval 强制人工审批（审批卡必到人）。构造期唯一生效
    // （热语义跟随 C5 立场：安全名单不热载，改名单重启 Agent 生效），
    // 与 ssrf_allowed_hosts 同款。缺键 = 仅内置名单。
    // （BUG-20261202-027：读取逻辑迁往 apply_sensitive_read_names，见上。）
    // （扩展计划）：子进程环境凭据清洗开关（默认开）。进程级静态，
    // 三处 spawn 点（agent loop exec/run_checks 闸 + nemesis-tools
    // shell/async_shell）统一查询；缺键 = 开（旧行为的唯偏离点是多剥
    // 凭据变量，属默认加固）。
    if let Some(b) = sec_json
        .as_ref()
        .and_then(|v| v.get("sanitize_child_env"))
        .and_then(|x| x.as_bool())
    {
        nemesis_utils::env_sanitize::set_child_env_sanitize_enabled(b);
        info!("[Security] sanitize_child_env: {}", b);
    }
    // #31（W1 安全图谱批，2026-11-19）：单机实例身份——workspace/identity.json
    // 持久 UUID（workspace 级：同 workspace 多进程共享身份）。注入审计链
    // （启用时新事件走 hash v2，instance_id 进防篡改覆盖）+ 启动日志归属
    // 锚点。fs 失败 = 瞬态身份（WARN，不阻塞启动）。
    let instance_identity =
        nemesis_utils::instance_identity::resolve_or_fallback(&common::workspace_path(home));
    // #2 审计携带级别（W2，2026-11-20）：审计事件盖当前档位（hash v3）
    // ——审计叙述「这条放行/拒绝发生在什么安全姿态下」，事后取证可按
    // 档位分层。档位从 config.json raw 读（与 gateway 态势日志同源；
    // typed bool 不适用场景无关——level 是字符串但 raw 读保「键缺席 vs
    // 非法值」区分度）。非法值 WARN + 按解析结果（basic）盖章；config
    // 读失败 = basic（与装配行为一致，不阻塞启动）。
    let (sec_level, invalid_level) = {
        let raw = nemesis_utils::fsutil::read_config_string(common::config_path(home))
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        nemesis_config::resolve_security_level_checked(raw.as_ref())
    };
    if let Some(bad) = invalid_level {
        warn!(
            "[Security] security.level='{bad}' 不是合法档位（basic/standard/strict/off），\
             审计链按 basic 盖章。请修正 config.json（大小写不敏感）。"
        );
    }
    let plugin = Arc::new(
        nemesis_security::pipeline::SecurityPlugin::new(security_config)
            .with_instance_id(Some(instance_identity.instance_id.clone()))
            .with_security_level(Some(sec_level.as_str().to_string())),
    );
    info!(
        "[Security] instance identity: {} (audit chain events stamped v2 when chain enabled)",
        instance_identity.instance_id
    );

    // Load security rules from config.security.json (mirrors Go's config loading)
    let sec_config_path = common::security_config_path(home);
    load_security_rules(&plugin, &sec_config_path);

    // （5.3b，批 5 2026-12-06）常态化巡检排程：load_security_rules 的
    // content_safety 装配臂极端早退（配置文件缺席且自愈失败）会留下 None
    // 槽——此处兜底补缺省配置（本地词表默认开语义不因装配路径打折），
    // 随后 patrol_interval_secs>0 即 spawn 周期巡检（内置题库喂审查漏斗 →
    // 台账落 <workspace>/logs/content_safety_patrol/）。巡检直调漏斗——
    // 不推进 6.5a 惩戒台账、不落审计链；sleep-first（短进程零开销）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    {
        if plugin.content_safety_config().is_none() {
            plugin.set_content_safety_config(
                nemesis_security::content_safety::ContentSafetyConfig::default(),
            );
        }
        if let Some(cs) = plugin.content_safety_config()
            && cs.patrol_interval_secs > 0
        {
            crate::security::content_safety_patrol::spawn_content_safety_patrol(
                Arc::clone(&plugin),
                common::workspace_path(home).join("logs"),
                cs.patrol_interval_secs,
                // BUG-20261218-012：进程终态令牌（gateway/run/acp 退出路径
                // 统一 cancel）——停机排空窗内巡检循环不再工作。
                crate::commands::gateway::shutdown::terminal_cancel_token().clone(),
            );
            info!(
                "[Security] content_safety patrol scheduled (interval={}s)",
                cs.patrol_interval_secs
            );
        }
    }

    // vault（计划）：config.security.json 的 typed
    // `limits` 段 → agent 限额注册表。缺省空表 = 全关；进程级滑动窗口，
    // 重启清零（计划诚实边界）。读失败按未配置处理（缺省语义一致，
    // 不阻塞启动）。
    let limit_rules = match nemesis_config::load_security_config(&sec_config_path) {
        Ok(sec) => {
            let mut rules = std::collections::BTreeMap::new();
            for (cat, r) in &sec.limits {
                rules.insert(
                    cat.clone(),
                    nemesis_agent::r#loop::limits::LimitRule {
                        max: r.max,
                        window_secs: r.window_secs,
                    },
                );
            }
            rules
        }
        Err(e) => {
            warn!("[Security] security.limits 读取失败（按未配置处理）: {e}");
            std::collections::BTreeMap::new()
        }
    };
    nemesis_agent::r#loop::limits::set_rules(limit_rules);

    // 硬拦保护路径（自杀形态，用户裁决：不进 exec_unknown_policy
    // 开关）：workspace root + home + `~`。判定在 auditor（命令归一化后扫）。
    // A- 豁免（同日用户裁决方案 1）：workspace root 注入为豁免路径——目标
    // 为 workspace 内严格后代时「后代臂」不硬拦（法定作业区日常删除交正常
    // 治理）；workspace 本体/祖先/home 非工作区部分照旧硬拦。
    let workspace_root = common::workspace_path(home);
    plugin.auditor().set_protected_paths(vec![
        home.to_string_lossy().to_string(),
        workspace_root.to_string_lossy().to_string(),
        "~".to_string(),
    ]);
    plugin
        .auditor()
        .set_self_destruct_exempt_path(&workspace_root.to_string_lossy());
    // pre-exec 扫描的相对脚本路径解析根（workspace，
    // 与保护路径同源）。未注入 = 相对路径不解析（诚实降级）。
    plugin.set_preexec_workspace_root(&workspace_root.to_string_lossy());

    // Full Access 编辑器放行开关(用户裁决):创建运行
    // 时态(**双关,不持久化——进程重启一律回关,必须用户手动再开**),同一
    // Arc 双注入:auditor(evaluate_request 短路判定)+ web editor handler
    // (WSAPI editor.get/set 读写 + SSE 广播)——统一定义。初始 roots =
    // 主 workspace;项目 registry 全部项目根由 editor.get/set 每次刷新
    // 纠正(运行期漂移 fail-safe)。headless `run` 共用本函数:槽安装无
    // 端口也无害。
    let editor_access = nemesis_security::editor_access::EditorAccessState::new();
    plugin.auditor().set_editor_access(editor_access.clone());
    nemesis_web::handlers::editor::install_editor_access(editor_access.clone());
    editor_access.set_workspace_roots(vec![workspace_root.to_string_lossy().to_string()]);

    // 免打扰开关（Part 2）：config.security.json 是
    // **持久真相源**（`security.approvals.auto_approve`，默认 false = 现网
    // 零变化），运行期投影同一 Arc 双注入：auditor（RequireApproval 臂
    // 自动放行 + 计数）+ web security handler（WSAPI status 透传 +
    // config.save 热翻）。初始值读 config.security.json 同一 typed 源
    // （limits 同款容错：读失败按缺省关处理，不阻塞启动）。headless
    // `run` 共用本函数：槽安装无端口也无害。
    let approvals_auto = match nemesis_config::load_security_config(&sec_config_path) {
        Ok(sec) => sec.approvals.auto_approve,
        Err(_) => false,
    };
    let approval_auto_state = std::sync::Arc::new(
        nemesis_security::approval_auto::ApprovalAutoApproveState::new(approvals_auto),
    );
    plugin
        .auditor()
        .set_approval_auto_approve(approval_auto_state.clone());
    nemesis_web::handlers::security::install_auto_approve(approval_auto_state);
    if approvals_auto {
        info!("[Security] approvals.auto_approve: true (unattended mode)");
    }

    // 凭据免打扰（2026-11-23 ABCD 批 A/B）：独立开关
    // `security.approvals.credential_auto_approve`（dispatch 凭据闸
    // credential_use 直卡通道的自动放行；全局免打扰开时凭据卡同样被罩，
    // 闸侧 ∨ 语义）。同一 Arc 双注入：AgentLoop（wiring
    // set_credential_auto_approve，agent_factory 三装配点读回）+ web vault
    // handler（vault.credential_status/set/stats 读写）。本态同时是统计面
    // 载体（counters + 记录环，运行期重启清零）。headless `run` 共用本
    // 函数：槽安装无端口也无害。
    let cred_auto = match nemesis_config::load_security_config(&sec_config_path) {
        Ok(sec) => sec.approvals.credential_auto_approve,
        Err(_) => false,
    };
    let credential_auto_state = std::sync::Arc::new(
        nemesis_security::credential_auto::CredentialAutoApproveState::new(cred_auto),
    );
    nemesis_web::handlers::vault::install_credential_auto(credential_auto_state);
    if cred_auto {
        info!("[Security] approvals.credential_auto_approve: true (credential gate unattended)");
    }

    // 会话级全部放行（长任务）：持久权威 = 会话
    // sidecar `{safe_key}.meta.json` 的 `allow_all` 字段（无 TTL 无自动关闭
    // ——纯手动开关，重启后从 sidecar 回载，与免打扰的 config 真相源形态
    // 不同）。运行期投影同一 Arc 双注入：auditor（RequireApproval 臂按
    // ctx.session_key 命中自动放行 + 计数）+ web security handler（WSAPI
    // 读写）。启动 hydrate 扫 `logs/session_logs/*.meta.json`（会话数量级，
    // 一次性成本；此后 auditor 判定零磁盘 IO）。headless `run` 共用本函数：
    // 槽安装无端口也无害。
    let session_allow_all_state =
        std::sync::Arc::new(nemesis_security::session_allow_all::SessionAllowAllState::new());
    session_allow_all_state.hydrate(nemesis_agent::chat_log::allow_all_sessions());
    plugin
        .auditor()
        .set_session_allow_all(session_allow_all_state.clone());
    nemesis_web::handlers::security::install_session_allow_all(session_allow_all_state);

    // Initialize audit log file (CFG-06：`audit_log_file_enabled` 此前被
    // 无视——注释声称生效但代码无条件初始化。现诚实接线：false = 跳过
    // JSONL 初始化；缺键 = true（默认开，旧行为）。审计链（Merkle）不受
    // 此键影响——两者是独立通道（链目录由上方审计链分支自建，不依赖
    // 本块执行）。
    // Log directory is always `{home}/workspace/logs/security_logs/`.
    // 委托 nemesis-path 唯一拼接点（web Logs 页 security 源同源读取）。
    let audit_dir = nemesis_path::resolve_audit_log_dir_in_workspace(&common::workspace_path(home))
        .to_string_lossy()
        .to_string();
    let audit_file_enabled = sec_json
        .as_ref()
        .and_then(|v| v.get("audit_log_file_enabled"))
        .and_then(|f| f.as_bool())
        .unwrap_or(true);
    if audit_file_enabled {
        // JSONL 结构化审计同步接线(与文本通道同开关、同目录):每条判定
        // 含 policy_rule(如 editor_access:*),审计页 security.audit 读
        // security_logs/*.jsonl 由此有数据(此前生产从未接线,审计页恒空)。
        plugin
            .auditor()
            .set_audit_jsonl_log(true, audit_dir.clone());
        if let Err(e) = plugin.init_audit_log_file(&audit_dir) {
            warn!("[Security] Failed to initialize security audit log: {}", e);
        } else {
            info!("[Security] Security audit log initialized: {}", audit_dir);
        }
    } else {
        info!(
            "[Security] Security audit log file disabled by config (audit_log_file_enabled=false)"
        );
    }

    info!("[Security] plugin enabled (injection handled by factory)");

    // Step 9c: Initialize scanner chain from config.scanner.json
    // Mirrors Go's initScannerChain() which calls LoadFromConfig() + chain.Start()
    // scanner feature 关 = 第 7 层已在 pipeline 内诚实短路（构造时 WARN），此处只记注记。
    #[cfg(feature = "scanner")]
    {
        let scanner_config_path = common::scanner_config_path(home);
        if scanner_config_path.exists() {
            if let Some(full_config) = load_scanner_full_config(&scanner_config_path)
                && !full_config.enabled.is_empty()
            {
                info!("[Security] Initializing scanner chain from config...");
                plugin.init_scanner_from_config(&full_config).await;
            }
        } else {
            info!(
                "[Security] Scanner config file not found: {}, scanner chain not initialized",
                scanner_config_path.display()
            );
        }
    }
    #[cfg(not(feature = "scanner"))]
    {
        info!(
            "[Security] scanner feature not compiled: virus scanning chain not initialized (layer 7 passes through)"
        );
    }

    Some(plugin)
}

/// `security` feature 编译掉时的空桩：headless `run` 与 gateway 共用同一
/// 调用点，返回 `None` = 无安全插件（与 feature 裁剪语义一致）。
/// 静态加密配置显式开启时诚实 WARN（feature off = vault 无宿主，DEK
/// 无处安放——明文照旧，不静默吞配置）。
#[cfg(not(feature = "security"))]
pub(crate) async fn build_security_plugin(home: &std::path::Path) -> Option<()> {
    if read_home_config_raw(home)
        .as_ref()
        .and_then(|v| v.get("security"))
        .and_then(|v| v.get("storage_encryption"))
        .and_then(|v| v.get("enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        tracing::warn!(
            "[StorageEnc] security.storage_encryption.enabled=true 但 security feature 未编译——静态加密不可用，明文照旧"
        );
    }
    None
}

/// `security` feature 编译掉时的显式注入空桩（与 [`build_security_plugin_with`]
/// 对称；生产路径不达，测试在非 security 组合下也不可达——签名对称保
/// 调用点免 cfg 分叉）。security-off 非测试构建无调用方 = 设计如此，
/// 豁免 dead_code。
#[cfg(not(feature = "security"))]
#[allow(dead_code)]
pub(crate) async fn build_security_plugin_with(
    _home: &std::path::Path,
    _security_enabled: bool,
) -> Option<()> {
    None
}

/// Apply the `layers.dlp` config from `config.security.json` onto a
/// [`nemesis_security::pipeline::SecurityPluginConfig`]（构造期字段，与
/// 层开关同阶段）。gateway（[`build_security_plugin`]）与校准
/// （`security_calibrate` 的只读生产同源装配）共用——生产面与校准面
/// 读同一份 DLP 配置，规则评估语义不漂移。缺键 = 保持当前值。
#[cfg(feature = "security")]
pub(crate) fn apply_dlp_config(
    sec_json: &serde_json::Value,
    config: &mut nemesis_security::pipeline::SecurityPluginConfig,
) {
    let Some(dlp) = sec_json
        .get("layers")
        .and_then(|l| l.get("dlp"))
        .and_then(|d| d.as_object())
    else {
        return;
    };
    if let Some(b) = dlp.get("enabled").and_then(|x| x.as_bool()) {
        config.dlp_enabled = b;
    }
    if let Some(s) = dlp.get("action").and_then(|x| x.as_str()) {
        config.dlp_action = s.to_string();
    }
    if let Some(arr) = dlp.get("rules").and_then(|x| x.as_array()) {
        config.dlp_enabled_rules = arr
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect();
    }
    if let Some(s) = dlp.get("low_confidence_action").and_then(|x| x.as_str()) {
        config.dlp_low_confidence_action = s.to_string();
    }
    if let Some(s) = dlp.get("inbound_action").and_then(|x| x.as_str()) {
        config.dlp_inbound_action = s.to_string();
    }
}

/// Apply the `layers.<name>.enabled` switches from `config.security.json`
/// onto a [`nemesis_security::pipeline::SecurityPluginConfig`] **before**
/// plugin construction — construction time is the only place layer engines
/// can be turned off (reload cannot rebuild layers).
///
/// real-machine e2e: `layers.ssrf.enabled=false` was silently ignored.
///
/// Absent keys keep the current value (caller passes defaults), mirroring
/// reload_config's `unwrap_or(current)` semantics.
#[cfg(feature = "security")]
pub(crate) fn apply_security_layer_switches(
    sec_json: &serde_json::Value,
    config: &mut nemesis_security::pipeline::SecurityPluginConfig,
) {
    let Some(layers) = sec_json.get("layers").and_then(|l| l.as_object()) else {
        return;
    };
    let flag = |key: &str, slot: &mut bool| {
        if let Some(b) = layers
            .get(key)
            .and_then(|d| d.get("enabled"))
            .and_then(|x| x.as_bool())
        {
            *slot = b;
        }
    };
    flag("injection", &mut config.injection_enabled);
    flag("command_guard", &mut config.command_guard_enabled);
    flag("credential", &mut config.credential_enabled);
    flag("ssrf", &mut config.ssrf_enabled);

    // SSRF 主机白名单（connector e2e 实需接线）：SsrfConfig
    // 一直支持 `allowed_hosts`（命中即跳过全部检查），但配置面此前不可达
    // ——唯一开关是整层 `enabled=false`，而那会把 guard 变 None，触发
    // connector http 绑定的 fail-closed 拒绝（层关 = 全拒，不是放行）。
    // 放行本机自建服务的正确姿势：`layers.ssrf.allowed_hosts: ["127.0.0.1"]`。
    if let Some(hosts) = layers
        .get("ssrf")
        .and_then(|d| d.get("allowed_hosts"))
        .and_then(|x| x.as_array())
    {
        config.ssrf_allowed_hosts = hosts
            .iter()
            .filter_map(|h| h.as_str())
            .map(String::from)
            .collect();
    }

    // CFG-06（死键接线）：注入检测阈值。原键
    // `layers.injection.extra.threshold` 此前只在 reload 里读后丢弃
    // （`_` 前缀），构造期从未读取——恒 Default 0.7，属假姿态。
    // 范围外值拒绝（warn）保持 Default。
    if let Some(t) = layers
        .get("injection")
        .and_then(|d| d.get("extra"))
        .and_then(|x| x.get("threshold"))
        .and_then(|v| v.as_f64())
    {
        if (0.0..=1.0).contains(&t) {
            config.injection_threshold = t;
        } else {
            tracing::warn!(
                value = t,
                "[Security] layers.injection.extra.threshold must be within [0,1]; keeping default"
            );
        }
    }
}

/// Apply the top-level `preexec_scan_enabled` switch（构造期判定面键，
/// BUG-20261202-027 抽公共）：生产（[`build_security_plugin`]）与校准
/// （`security_calibrate` 的只读生产同源装配）共用——校准漏接时，部署
/// `preexec_scan_enabled=false` 的部署面会被校准按默认开重放（假 FP）。
/// 缺键/非布尔 = 保持当前值（Default true）。
#[cfg(feature = "security")]
pub(crate) fn apply_preexec_scan_enabled(
    sec_json: &serde_json::Value,
    config: &mut nemesis_security::pipeline::SecurityPluginConfig,
) {
    if let Some(b) = sec_json
        .get("preexec_scan_enabled")
        .and_then(|x| x.as_bool())
    {
        config.preexec_scan_enabled = b;
        info!("[Security] preexec_scan_enabled: {}", b);
    }
}

/// Apply the top-level `sensitive_read_names` extension list（构造期判定面
/// 键，BUG-20261202-027 抽公共）：生产与校准共用——校准漏接时，部署扩展
/// 名单的 FileRead 命中（force_approval）会被校准按内置名单重放报 allow
/// （**假 FN**，比假 FP 更糟：校准报告宣称部署面实为部署面子集）。
/// 缺键/非数组 = 保持当前值；非字符串条目忽略；空数组不覆盖（与旧行为
/// 一致：Default 空表 + Matcher 内置名单恒在）。
#[cfg(feature = "security")]
pub(crate) fn apply_sensitive_read_names(
    sec_json: &serde_json::Value,
    config: &mut nemesis_security::pipeline::SecurityPluginConfig,
) {
    let Some(names) = sec_json
        .get("sensitive_read_names")
        .and_then(|x| x.as_array())
    else {
        return;
    };
    let extra: Vec<String> = names
        .iter()
        .filter_map(|n| n.as_str())
        .map(String::from)
        .collect();
    if !extra.is_empty() {
        info!(
            "[Security] sensitive_read_names: {} extra entries merged with builtin list",
            extra.len()
        );
        config.sensitive_read_names = extra;
    }
}

/// 解析一个规则数组（`{pattern, action, comment}` 条目）为 SecurityRule
/// 列表（[`load_security_rules`] 各段共用助手）。
///
/// BUG-20261124-039：旧形态 `filter_map` + `?` 对畸形条目（缺 pattern /
/// action 或非字符串）静默丢弃、零日志——deny 规则不生效的 fail-open
/// 缺口零信号（条目级先例补齐：键级 = dir_rules/directory_rules 别名
/// WARN，文件级 = scanner 配置读失败 loud）。现在逐条目检查，被丢弃的
/// 条目 WARN 带段名与数组下标（`section[i]`），合法兄弟条目照常存活；
/// value 非数组（含 Null 占位）= 空规则集，维持旧行为。
#[cfg(feature = "security")]
pub(crate) fn parse_rules(
    section: &str,
    value: &serde_json::Value,
) -> Vec<nemesis_security::types::SecurityRule> {
    use nemesis_security::types::SecurityRule;

    let Some(arr) = value.as_array() else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(pattern) = item.get("pattern").and_then(|v| v.as_str()) else {
            warn!(
                "[Security] {section}[{idx}] 规则条目缺少 pattern 字符串字段，已跳过（deny 规则静默失效方向，请修正 config.security.json）"
            );
            continue;
        };
        let Some(action) = item.get("action").and_then(|v| v.as_str()) else {
            warn!(
                "[Security] {section}[{idx}] 规则条目缺少 action 字符串字段，已跳过（deny 规则静默失效方向，请修正 config.security.json）"
            );
            continue;
        };
        rules.push(SecurityRule {
            pattern: pattern.to_string(),
            action: action.to_string(),
            comment: item
                .get("comment")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            // （#37 实例级权限）资源实例约束：缺键 = 空 = 任意实例（旧
            // 行为）；非空走 auditor 资源闸（match_resource_rule 通配）。
            resource: item
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    rules
}

/// Load security rules from `config.security.json` and apply to the SecurityPlugin.
///
/// Parses the JSON config file's `file_rules`, `dir_rules`, `process_rules`, etc.
/// and registers them as ABAC rules on the auditor. Also sets `default_action`.
///
/// Note: layer on/off toggles (`layers.*.enabled`) are NOT applied here —
/// layers are constructed (or not) at `SecurityPlugin::new()` time, so the
/// toggles are applied by [`apply_security_layer_switches`] before construction.
#[cfg(feature = "security")]
pub(crate) fn load_security_rules(
    plugin: &Arc<nemesis_security::pipeline::SecurityPlugin>,
    config_path: &std::path::Path,
) {
    use nemesis_security::types::OperationType;

    if !config_path.exists() {
        // 之后此处只在 ensure_security_config 自愈写入失败时可达——
        // 那是必须让人看见的异常（ABAC 规则空 + 全拒风险），不能 info 悄过。
        warn!(
            "[Security] config file not found and self-heal did not produce it: {}, using defaults (ABAC rules empty)",
            config_path.display()
        );
        return;
    }

    let data = match nemesis_utils::fsutil::read_config_string(config_path) {
        Ok(d) => d,
        Err(e) => {
            warn!("[Security] Failed to read security config: {}", e);
            return;
        }
    };

    let config: serde_json::Value = match serde_json::from_str(&data) {
        Ok(v) => v,
        Err(e) => {
            warn!("[Security] Failed to parse security config JSON: {}", e);
            return;
        }
    };

    // Set default_action
    if let Some(action) = config.get("default_action").and_then(|v| v.as_str()) {
        plugin.auditor().set_default_action(action);
        info!("[Security] default_action: {}", action);
    }

    // （用户裁决）：exec/spawn 未知命令姿态开关。键存在才
    // 注入——老配置缺键保持 auditor 空串（= default_action 旧行为），
    // 不悄悄变语义。
    if let Some(policy) = config.get("exec_unknown_policy").and_then(|v| v.as_str()) {
        plugin.auditor().set_exec_unknown_policy(policy);
        info!("[Security] exec_unknown_policy: {}", policy);
    }

    // （用户裁决）：guardian（LLM judge）故障姿态开关。
    // 键存在才注入；空串语义 = 旧行为（Err 落空放行）。
    if let Some(policy) = config
        .get("guardian_failure_policy")
        .and_then(|v| v.as_str())
    {
        plugin.set_guardian_failure_policy(policy);
        info!("[Security] guardian_failure_policy: {}", policy);
    }

    // 无上下文 LLM 命令审计（默认 off）：覆盖面开关。
    // 键存在才注入——缺键 = 空串 = off（judge 不装配，零 LLM 成本，连旧
    // CRITICAL 审都不跑）。装配点（gateway set_judge）与消费点（agent
    // loop guardian_should_review）同读 plugin 上这一份。
    if let Some(mode) = config.get("guardian_mode").and_then(|v| v.as_str()) {
        plugin.set_guardian_mode(mode);
        info!("[Security] guardian_mode: {}", mode);
    }

    // （W5 #50）出侧语义风险审查（guardian 出侧版，默认 false）：
    // 覆盖面开关 + 故障姿态开关，键存在才注入——缺键 = false = 审查器
    // 不装配（零 LLM 成本）。装配点（gateway set_output_reviewer）与
    // 消费点（agent loop finish_message semantic_review_outbound）同读
    // plugin 上这一份。
    #[cfg(feature = "compliance")]
    if let Some(enabled) = config
        .get("output_semantic_review")
        .and_then(|v| v.as_bool())
    {
        plugin.set_output_semantic_review(enabled);
        info!("[Security] output_semantic_review: {}", enabled);
    }
    #[cfg(feature = "compliance")]
    if let Some(policy) = config
        .get("output_review_failure_policy")
        .and_then(|v| v.as_str())
    {
        plugin.set_output_review_failure_policy(policy);
        info!("[Security] output_review_failure_policy: {}", policy);
    }

    // （批 2 2026-12-06 类目化）出侧审查类目子集：裸 JSON 键
    // `output_review_categories`（字符串数组）。空数组/缺键 = 空 Vec =
    // 全类目（缺省语义不变——装配侧组装全类目常量形态）；未知 id
    // WARN 丢弃；非字符串项 WARN 跳过；形状非法（非数组）WARN + 按
    // 全类目处理。配置层在这里裁决完，插件只存结果（装配侧不再猜）。
    #[cfg(feature = "compliance")]
    {
        let mut active: Vec<String> = Vec::new();
        if let Some(v) = config.get("output_review_categories") {
            match v.as_array() {
                Some(arr) => {
                    for item in arr {
                        match item.as_str() {
                            Some(id) => {
                                if nemesis_prompts::output_review::CATEGORY_IDS.contains(&id) {
                                    active.push(id.to_string());
                                } else {
                                    warn!(
                                        "[Security] output_review_categories 未知类目 id `{}`，已丢弃（有效值：{}）",
                                        id,
                                        nemesis_prompts::output_review::CATEGORY_IDS.join(", ")
                                    );
                                }
                            }
                            None => {
                                warn!("[Security] output_review_categories 含非字符串项，已跳过")
                            }
                        }
                    }
                }
                None => warn!(
                    "[Security] output_review_categories 形状非法（应为字符串数组），按全类目处理"
                ),
            }
        }
        plugin.set_output_review_categories(active);
        let active_n = plugin.output_review_categories().len();
        if active_n > 0 {
            info!(
                "[Security] output_review_categories: {} 类（其余关闭）",
                active_n
            );
        }
    }

    // （W6 #17/#18/#19 → 批 5 语义升级 2026-12-06）内容安全出站审查：
    // 裸 JSON 键 `content_safety` 段（object）整体注入——endpoint（规范化
    // 审核端点）/ timeout_ms / failure_policy（open|closed）/ wordlist
    //（#18 本地词表）/ templates（#19 代答模板覆盖）/ max_chars /
    // builtin_wordlist（内置资产词表，缺省 true = 本地词表默认开）/
    // patrol_interval_secs / strike（6.5a 惩戒阈值）。**段缺席也注入缺省
    // 配置**（本地词表默认开——内置全域词表零网络成本参与出站扫描；
    // onboard 旧部署点零迁移生效）。形状非法 loud WARN + 跳过（不猜不
    // 静默）；is_enabled=false（builtin_wordlist=false 且端点/词表全空）
    // 时诚实 log。
    #[cfg(feature = "compliance")]
    match config.get("content_safety") {
        Some(v) => match serde_json::from_value::<
            nemesis_security::content_safety::ContentSafetyConfig,
        >(v.clone())
        {
            Ok(cs) => {
                let enabled = cs.is_enabled();
                plugin.set_content_safety_config(cs);
                if enabled {
                    info!("[Security] content_safety: enabled");
                } else {
                    info!(
                        "[Security] content_safety segment present but disabled (builtin_wordlist=false, no endpoint, no wordlist)"
                    );
                }
            }
            Err(e) => {
                warn!(
                    "[Security] content_safety 段形状非法，已跳过（不启用）: {}",
                    e
                );
            }
        },
        None => {
            let cs = nemesis_security::content_safety::ContentSafetyConfig::default();
            plugin.set_content_safety_config(cs);
            info!(
                "[Security] content_safety: defaults (builtin wordlist on, no endpoint configured)"
            );
        }
    }

    // File rules
    if let Some(file_rules) = config.get("file_rules") {
        let read_rules = parse_rules(
            "file_rules.read",
            file_rules.get("read").unwrap_or(&serde_json::Value::Null),
        );
        let write_rules = parse_rules(
            "file_rules.write",
            file_rules.get("write").unwrap_or(&serde_json::Value::Null),
        );
        let delete_rules = parse_rules(
            "file_rules.delete",
            file_rules.get("delete").unwrap_or(&serde_json::Value::Null),
        );
        let append_rules = parse_rules(
            "file_rules.append",
            file_rules.get("append").unwrap_or(&serde_json::Value::Null),
        );

        plugin.set_rules(OperationType::FileRead, read_rules);
        plugin.set_rules(OperationType::FileWrite, write_rules.clone());
        plugin.set_rules(OperationType::FileDelete, delete_rules);
        if !append_rules.is_empty() {
            // append uses FileWrite rules as well
            let mut combined = write_rules;
            combined.extend(append_rules);
            plugin.set_rules(OperationType::FileWrite, combined);
        }
        info!("[Security] file_rules loaded");
    }

    // Dir rules —— 键名真相源 `dir_rules`；`directory_rules` 是出厂模板的
    // 历史键名。F-（真机实证）：键名失配曾导致模板整段目录
    // 规则静默失明（if let 不命中、无任何告警），叠加模板 default_action=
    // allow 形成目录删除裸奔面（worker agent rm 掉自身 home 的真实事故）。
    // 现读作别名并 WARN 提示改名；两者同现时 `dir_rules` 优先。
    let dir_rules_value = config.get("dir_rules").or_else(|| {
        let legacy = config.get("directory_rules");
        if legacy.is_some() {
            warn!(
                "[Security] 安全配置使用了历史键名 directory_rules（已按 dir_rules 生效）；请将键改名为 dir_rules 以对齐——别名将在后续版本移除"
            );
        }
        legacy
    });
    if let Some(dir_rules) = dir_rules_value {
        let read_rules = parse_rules(
            "dir_rules.read",
            dir_rules.get("read").unwrap_or(&serde_json::Value::Null),
        );
        let create_rules = parse_rules(
            "dir_rules.create",
            dir_rules.get("create").unwrap_or(&serde_json::Value::Null),
        );
        let delete_rules = parse_rules(
            "dir_rules.delete",
            dir_rules.get("delete").unwrap_or(&serde_json::Value::Null),
        );

        plugin.set_rules(OperationType::DirRead, read_rules);
        plugin.set_rules(OperationType::DirCreate, create_rules);
        plugin.set_rules(OperationType::DirDelete, delete_rules);
        info!("[Security] dir_rules loaded");
    }

    // Process rules
    if let Some(proc_rules) = config.get("process_rules") {
        let exec_rules = parse_rules(
            "process_rules.exec",
            proc_rules.get("exec").unwrap_or(&serde_json::Value::Null),
        );
        let spawn_rules = parse_rules(
            "process_rules.spawn",
            proc_rules.get("spawn").unwrap_or(&serde_json::Value::Null),
        );
        let kill_rules = parse_rules(
            "process_rules.kill",
            proc_rules.get("kill").unwrap_or(&serde_json::Value::Null),
        );
        let suspend_rules = parse_rules(
            "process_rules.suspend",
            proc_rules
                .get("suspend")
                .unwrap_or(&serde_json::Value::Null),
        );

        plugin.set_rules(OperationType::ProcessExec, exec_rules);
        plugin.set_rules(OperationType::ProcessSpawn, spawn_rules);
        plugin.set_rules(OperationType::ProcessKill, kill_rules);
        plugin.set_rules(OperationType::ProcessSuspend, suspend_rules);
        info!("[Security] process_rules loaded");
    }

    // Network rules
    if let Some(net_rules) = config.get("network_rules") {
        let request_rules = parse_rules(
            "network_rules.request",
            net_rules.get("request").unwrap_or(&serde_json::Value::Null),
        );
        let download_rules = parse_rules(
            "network_rules.download",
            net_rules
                .get("download")
                .unwrap_or(&serde_json::Value::Null),
        );
        let upload_rules = parse_rules(
            "network_rules.upload",
            net_rules.get("upload").unwrap_or(&serde_json::Value::Null),
        );

        plugin.set_rules(OperationType::NetworkRequest, request_rules);
        plugin.set_rules(OperationType::NetworkDownload, download_rules);
        plugin.set_rules(OperationType::NetworkUpload, upload_rules);
        info!("[Security] network_rules loaded");
    }

    // Hardware rules
    if let Some(hw_rules) = config.get("hardware_rules") {
        let i2c_rules = parse_rules(
            "hardware_rules.i2c",
            hw_rules.get("i2c").unwrap_or(&serde_json::Value::Null),
        );
        let spi_rules = parse_rules(
            "hardware_rules.spi",
            hw_rules.get("spi").unwrap_or(&serde_json::Value::Null),
        );
        let gpio_rules = parse_rules(
            "hardware_rules.gpio",
            hw_rules.get("gpio").unwrap_or(&serde_json::Value::Null),
        );

        plugin.set_rules(OperationType::HardwareI2C, i2c_rules);
        plugin.set_rules(OperationType::HardwareSPI, spi_rules);
        plugin.set_rules(OperationType::HardwareGPIO, gpio_rules);
        info!("[Security] hardware_rules loaded");
    }

    // Registry rules
    if let Some(reg_rules) = config.get("registry_rules") {
        let read_rules = parse_rules(
            "registry_rules.read",
            reg_rules.get("read").unwrap_or(&serde_json::Value::Null),
        );
        let write_rules = parse_rules(
            "registry_rules.write",
            reg_rules.get("write").unwrap_or(&serde_json::Value::Null),
        );
        let delete_rules = parse_rules(
            "registry_rules.delete",
            reg_rules.get("delete").unwrap_or(&serde_json::Value::Null),
        );

        plugin.set_rules(OperationType::RegistryRead, read_rules);
        plugin.set_rules(OperationType::RegistryWrite, write_rules);
        plugin.set_rules(OperationType::RegistryDelete, delete_rules);
        info!("[Security] registry_rules loaded");
    }

    // （#38 链式访问控制）链条声明表：顶层键 `chains`（可选数组）。解析
    // 后 set_chains 热注入；空/缺键 = 功能关（旧行为字节不变）。
    if let Some(chains) = config.get("chains").and_then(|v| v.as_array()) {
        let parsed = parse_chains(chains);
        let kept = parsed.len();
        plugin.set_chains(parsed);
        info!("[Security] chains loaded ({} rules)", kept);
    }

    info!("[Security] config loaded from {}", config_path.display());
}

/// （#38 链式访问控制）解析 `chains` 数组：四维 glob 字段全部可选（缺键
/// = 空 = 该维度不约束），`tool` 是适用域锚点——空 tool 条目 loud WARN
/// 跳过（不进 runtime，否则该条要么永不适用要么被误当全局）。
#[cfg(feature = "security")]
pub(crate) fn parse_chains(
    value: &[serde_json::Value],
) -> Vec<nemesis_security::pipeline::ChainRule> {
    let mut chains = Vec::new();
    for (idx, item) in value.iter().enumerate() {
        let tool = item
            .get("tool")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if tool.is_empty() {
            warn!(
                "[Security] chains[{idx}] 缺少 tool 字符串字段（适用域锚点），已跳过（请补 tool，如 \"web_fetch\" / \"mcp_*\"）"
            );
            continue;
        }
        chains.push(nemesis_security::pipeline::ChainRule {
            tool,
            resource: item
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            user: item
                .get("user")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            source: item
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            comment: item
                .get("comment")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    chains
}

/// Load scanner full config from `config.scanner.json`.
///
/// Returns None if the file doesn't exist or can't be parsed. 读失败/JSON
/// 损坏 loud warn（BUG-20261113-134）：文件在但读不出来 = 第 7 层链静默
/// 不装配（fail-open 方向），必须让人看见——与 load_security_rules /
/// security.limits 对同类损坏的告警纪律同源；返回值语义不变（None =
/// 未配置），只补可观测性。
#[cfg(feature = "scanner")]
pub(crate) fn load_scanner_full_config(
    config_path: &std::path::Path,
) -> Option<nemesis_security::scanner::ScannerFullConfig> {
    let data = match nemesis_utils::fsutil::read_config_string(config_path) {
        Ok(d) => d,
        Err(e) => {
            warn!(
                "[Security] Failed to read scanner config: {}, scanner chain not initialized",
                e
            );
            return None;
        }
    };
    let json: serde_json::Value = match serde_json::from_str(&data) {
        Ok(v) => v,
        Err(e) => {
            warn!(
                "[Security] Failed to parse scanner config JSON: {}, scanner chain not initialized",
                e
            );
            return None;
        }
    };

    let enabled: Vec<String> = json
        .get("enabled")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let engines: std::collections::HashMap<String, serde_json::Value> = json
        .get("engines")
        .and_then(|v| v.as_object())
        .map(|map| map.clone().into_iter().collect())
        .unwrap_or_default();

    Some(nemesis_security::scanner::ScannerFullConfig { enabled, engines })
}

/// B7（2026-10-13）：guardian judge / 出侧审查器共用的模型通道三级阶梯
///（单一真相源；批 2 2026-12-06 从 `commands/gateway/runtime.rs` 迁入——
/// 出侧审查器装配下沉 `bridges::attach_output_reviewer` 五入口同源后，
/// lane 不再是 gateway runtime 私有件）。优先级：`agents.guardian_model`
///（审计专用——审计点独立于 /compact 杂务，可单独选档）→
/// `agents.small_model`（杂务通道，/compact 先例）→ 主模型。各级未配置 /
/// 解析失败 / provider 构造失败 = 提示 + 落下一级，绝不阻断启动。返回
/// (provider, model, 来源描述)。
#[cfg(feature = "security")]
pub(crate) fn resolve_guardian_judge_lane(
    cfg: &nemesis_config::Config,
    home: &std::path::Path,
    main_provider: Arc<dyn nemesis_providers::router::LLMProvider>,
    main_model: &str,
) -> (
    Arc<dyn nemesis_providers::router::LLMProvider>,
    String,
    String,
) {
    // 单级尝试：model_ref → resolve → FactoryConfig → create_provider。
    // Err = 该级不可用的原因（调用方落下一级；两类失败消息在级内分别 warn）。
    fn try_rung(
        cfg: &nemesis_config::Config,
        home: &std::path::Path,
        model_ref: &str,
    ) -> std::result::Result<(Arc<dyn nemesis_providers::router::LLMProvider>, String), String>
    {
        let resolution = nemesis_config::resolve_model_config(cfg, model_ref)
            .map_err(|e| format!("not resolvable ({e})"))?;
        let judge_factory_cfg = nemesis_providers::factory::FactoryConfig {
            proxy: resolution.proxy.clone(),
            stream_mode: resolution.stream_mode.clone(),
            cache_breakpoints: resolution.cache_breakpoints,
            extra_body: resolution.extra_body.clone(),
            llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
            api_key: resolution.api_key.clone(),
            api_base: resolution.api_base.clone(),
            workspace: home.join("workspace").to_string_lossy().to_string(),
            connect_mode: resolution.connect_mode.clone(),
            protocol: resolution.protocol.clone(),
            timeout_secs: resolution.timeout_secs,
            account_id: String::new(),
            headers: std::collections::HashMap::new(),
        };
        let provider = nemesis_providers::factory::create_provider(&judge_factory_cfg)
            .map_err(|e| format!("provider create failed ({e})"))?;
        Ok((provider, resolution.model_name))
    }

    // 级 1：guardian_model 专用通道。
    if let Some(guardian_ref) = cfg
        .agents
        .guardian_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match try_rung(cfg, home, guardian_ref) {
            Ok((provider, model)) => {
                return (provider, model, format!("guardian model '{guardian_ref}'"));
            }
            Err(e) => warn!(
                "[Gateway] Guardian judge: agents.guardian_model '{}' {e}; falling to agents.small_model ladder",
                guardian_ref
            ),
        }
    }

    // 级 2：small_model 杂务通道。
    if let Some(small_ref) = cfg
        .agents
        .small_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match try_rung(cfg, home, small_ref) {
            Ok((provider, model)) => {
                return (provider, model, format!("small model '{small_ref}'"));
            }
            Err(e) => warn!(
                "[Gateway] Guardian judge: agents.small_model '{}' {e}; falling back to the main model",
                small_ref
            ),
        }
    }

    // 级 3：主模型回落（两级均未配置才 info 提示；失败落下的已有各自 warn）。
    if cfg.agents.guardian_model.is_none() && cfg.agents.small_model.is_none() {
        info!(
            "[Gateway] Guardian judge: agents.guardian_model/agents.small_model not configured; using the main model (set agents.guardian_model to keep audit cost off the main model)"
        );
    }
    (
        main_provider,
        main_model.to_string(),
        "main model".to_string(),
    )
}

#[cfg(all(test, feature = "security"))]
mod migration_tests;
