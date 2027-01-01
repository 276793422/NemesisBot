//! 架构依赖矩阵门禁（扩展计划 T3）：把 crate 间依赖方向的分层纪律
//! 测试化——违规 = 测试失败 = CI 红。
//!
//! 用 toml 解析 workspace 各 crate 的 Cargo.toml，断言 crate 间依赖方向符合
//! 既定分层。规则集编码的是**当前真实分层**（先核实现状再立规）；
//! 新增依赖若违反规则，要么改代码要么显式修订规则并说明理由。
//!
//! 只看 `[dependencies]` 与 `[target.*.dependencies]`；dev-dependencies /
//! build-dependencies 不在架构分层约束内（测试/构建期反向引用是合法的）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 一条分层规则。
pub enum Rule {
    /// 零内部依赖（最底层 crate）。
    ZeroInternal,
    /// 内部依赖白名单（只允许列表内的 nemesis-* crate）。
    Only(&'static [&'static str]),
    /// 内部依赖黑名单（禁止出现列表内的 nemesis-* crate）。
    Forbidden(&'static [&'static str]),
}

pub fn rules() -> Vec<(&'static str, Rule)> {
    vec![
        // R1: 类型层是根，不依赖任何内部 crate。
        ("nemesis-types", Rule::ZeroInternal),
        // R2: 消息总线只认类型。
        ("nemesis-bus", Rule::Only(&["nemesis-types"])),
        // R3: agent 是引擎，不得反向依赖呈现层/通道层/产品层。
        (
            "nemesis-agent",
            Rule::Forbidden(&[
                "nemesis-web",
                "nemesis-channels",
                "nemesis-desktop",
                "nemesis-board",
                // R15（紫微 M3）：窄门面——rev/profile 只准经 nemesis-ziwei 消费
                "nemesis-ziwei-rev",
                "nemesis-ziwei-profile",
            ]),
        ),
        // R4: provider 层只认类型 + 叶子工具 crate。T2a（扩展计划 D4，
        // 2026-09-24）：错误分类纯逻辑下沉 nemesis-utils（错误分类单一
        // 真相源落公共叶子，providers 保留薄富化委托——该设计不因下述
        // 依赖升级而变：utils 仍在更低层，两侧同消费）。
        // 2026-12-10（vision 闸 lane 感知批）：agent 的 nemesis-providers
        // 从 dev-dep 升正依赖——通道载图判定与 provider 选路同源
        // （lane_carries_images 消费 resolve_provider_selection 单点）。
        // R3 对 agent 是黑名单制、providers 不在列，本矩阵无需改规则；
        // 依赖方向仍无环（providers 只认 types/utils）。
        (
            "nemesis-providers",
            Rule::Only(&["nemesis-types", "nemesis-utils"]),
        ),
        // R5: 安全层不得依赖引擎/呈现/通道。
        (
            "nemesis-security",
            Rule::Forbidden(&["nemesis-agent", "nemesis-web", "nemesis-channels"]),
        ),
        // R6: 沙盒层不得依赖引擎/呈现。
        (
            "nemesis-sandbox",
            Rule::Forbidden(&["nemesis-agent", "nemesis-web"]),
        ),
        // R7: 通道层不得依赖引擎/呈现（出站靠 bus 消息，不走直接调用）。
        (
            "nemesis-channels",
            Rule::Forbidden(&[
                "nemesis-agent",
                "nemesis-web",
                // R15（紫微 M3）：窄门面——rev/profile 只准经 nemesis-ziwei 消费
                "nemesis-ziwei-rev",
                "nemesis-ziwei-profile",
            ]),
        ),
        // R8（§四.4）：connectors 是连接器域逻辑层，不得依赖呈现/通道/
        // 桌面/看板/服务编排层——经 web handler 与 nemesisbot connector_tools
        // 上行。实测（cargo tree --edges normal）：只依赖 nemesis-security。
        (
            "nemesis-connectors",
            Rule::Forbidden(&[
                "nemesis-web",
                "nemesis-channels",
                "nemesis-desktop",
                "nemesis-board",
                "nemesis-services",
            ]),
        ),
        // R9（§四.4）：呈现层不反噬通道层——web 是 handler 集合，通道
        // 经 bus 出站；desktop 是桌面集成。实测：两者均不在 web 依赖里。
        (
            "nemesis-web",
            Rule::Forbidden(&[
                "nemesis-channels",
                "nemesis-desktop",
                // R15（紫微 M3）：窄门面——rev/profile 只准经 nemesis-ziwei 消费
                "nemesis-ziwei-rev",
                "nemesis-ziwei-profile",
            ]),
        ),
        // R10：看板数据层（issue/评论/项目模型 + SQLite 存储）不得依赖
        // 引擎/呈现/通道/桌面——board 的消费方是 web handler 与 bot 命令。
        // 实测：path/prompts/types。
        (
            "nemesis-board",
            Rule::Forbidden(&[
                "nemesis-agent",
                "nemesis-web",
                "nemesis-channels",
                "nemesis-desktop",
            ]),
        ),
        // R11：Forge 自学习框架不得依赖引擎/呈现/通道/桌面——经 forge_bridge
        // 工具与 bot forge 命令上行。实测：path/plugin/prompts/types/utils。
        (
            "nemesis-forge",
            Rule::Forbidden(&[
                "nemesis-agent",
                "nemesis-web",
                "nemesis-channels",
                "nemesis-desktop",
            ]),
        ),
        // R12：集群编排层不得依赖引擎/呈现/通道/桌面——节点侧 agent 由
        // bot 装配（cluster_agent），cluster 本体只做发现/RPC/快照。
        // 实测：config/path/prompts/types/utils。
        (
            "nemesis-cluster",
            Rule::Forbidden(&[
                "nemesis-agent",
                "nemesis-web",
                "nemesis-channels",
                "nemesis-desktop",
            ]),
        ),
        // R13（紫微 M3，决议 8①）：rev 是纯二进制分析层（输入 = 字节 + PE
        // 元数据，无进程/管道访问），只认公共叶子；profile 是数据层（模型 +
        // 存储），只认公共叶子。实测：两者都只依赖 nemesis-utils。
        ("nemesis-ziwei-rev", Rule::Only(&["nemesis-utils"])),
        ("nemesis-ziwei-profile", Rule::Only(&["nemesis-utils"])),
        // R14（紫微 M3，决议 8①）：门面是 bot 侧唯一组装点——可依赖
        // profile/rev/utils + injector（windows 注入链）。LLM 经 OnceLock
        // 钩子注入，不经 provider 直接依赖。
        (
            "nemesis-ziwei",
            Rule::Only(&[
                "nemesis-ziwei-profile",
                "nemesis-ziwei-rev",
                "nemesis-utils",
                "nemesis-injector",
            ]),
        ),
        // ===== R16+（2026-12-02 全量覆盖，BUG-20261202-034）：此前矩阵只
        // 立 15 条，其余 42 个 nemesis-* 命名 crate（crates/ 下 41 个 +
        // test-tools 的 build-config，全 workspace 共 57 个）的依赖方向
        // 完全不受约束（新增 crate 默认逃逸）。以下按当前真实依赖现状立
        // 白名单（Only/零依赖），白名单制 = 新增依赖必须显式抬规则（与
        // 门禁设计哲学一致）。已核实的横切追认：voice 实现
        // channels::base::VoiceTranscriber trait（实现方依赖定义方的正常
        // 形态）；plugins-wasm 复用 connectors 的 manifest 解析器常量。
        // ---- 零内部依赖层（现状验证）----
        ("nemesis-utils", Rule::ZeroInternal),
        ("nemesis-prompts", Rule::ZeroInternal),
        ("nemesis-observer", Rule::ZeroInternal),
        ("nemesis-mail-protocol", Rule::ZeroInternal),
        ("nemesis-health", Rule::ZeroInternal),
        ("nemesis-plugin-sdk", Rule::ZeroInternal),
        ("nemesis-exec-protocol", Rule::ZeroInternal),
        ("nemesis-routing", Rule::ZeroInternal),
        ("nemesis-sysint", Rule::Only(&["nemesis-utils"])),
        ("nemesis-injector", Rule::ZeroInternal),
        // test-tools 的构建配置器（menuconfig TUI，独立 bin）；nemesis-*
        // 命名的 workspace 工具 crate 同样入册（零内部依赖现状）。
        ("nemesis-build-config", Rule::ZeroInternal),
        // ---- 基础层（types/config/path/data/… 的直接消费方）----
        ("nemesis-path", Rule::Only(&["nemesis-utils"])),
        (
            "nemesis-config",
            Rule::Only(&["nemesis-types", "nemesis-utils"]),
        ),
        ("nemesis-data", Rule::Only(&["nemesis-utils"])),
        ("nemesis-verify", Rule::Only(&["nemesis-utils"])),
        ("nemesis-auth", Rule::Only(&["nemesis-utils"])),
        ("nemesis-logger", Rule::Only(&["nemesis-utils"])),
        ("nemesis-events", Rule::Only(&["nemesis-utils"])),
        // goals 引入 types（BUG-20261216-011）：会话资源面板接线（a8910b740）
        // 让 goals 实现 nemesis_types::resources::GlobalResourceProvider
        // （CategoryView/ProviderMeta/ResourceCtx 词汇面）——types 是
        // workspace 共享词汇层（bus 同款形态），goals 属域数据 crate，
        // 依 vocabulary 层与矩阵分层方向一致，显式修订规则并说明理由。
        (
            "nemesis-goals",
            Rule::Only(&["nemesis-types", "nemesis-utils"]),
        ),
        ("nemesis-eval-proxy", Rule::Only(&["nemesis-utils"])),
        ("nemesis-lsp", Rule::Only(&["nemesis-utils"])),
        // http-pool 基础层化（BUG-20261202-048）：本条原在上方零内部依赖
        // 段（BUG-20261202-034 按当时现状追认）；BUG-20261202-046 为
        // reqwest 错误日志脱敏（BUG-20261202-037 凭据泄漏族纪律）引入
        // nemesis_utils::http_redact::reqwest_error_for_log。二选一按门禁
        // 头部哲学「改代码或显式修订规则并说明理由」裁决：脱敏是
        // workspace 级单一真相源（8 消费方），复制进 http-pool 即安全
        // 脱敏双真相源漂移，严格更差；而 http-pool→utils 与基础层
        // path/data/verify/auth/logger/events/goals/eval-proxy/lsp 同形，
        // 零依赖段本就是现状快照非隔离设计。故抬规则：零依赖 → 只认 utils。
        ("nemesis-http-pool", Rule::Only(&["nemesis-utils"])),
        ("nemesis-taskstore", Rule::Only(&["nemesis-types"])),
        (
            "nemesis-mcp",
            Rule::Only(&["nemesis-config", "nemesis-utils"]),
        ),
        (
            "nemesis-browser",
            Rule::Only(&["nemesis-config", "nemesis-utils"]),
        ),
        // webchat 网关：浏览器驱动底座之上、bot 主装配之下——只准依赖
        // nemesis-browser（engine 直接消费 CdpConn/BrowserSession/
        // BrowserManager/WebAction；config/adapter/error 等自带）+
        // nemesis-utils（基建叶，配置持久化原子写家族规范；
        // BUG-20261211-031）。
        (
            "nemesis-webchat",
            Rule::Only(&["nemesis-browser", "nemesis-utils"]),
        ),
        ("nemesis-plugin", Rule::Only(&["nemesis-http-pool"])),
        (
            "nemesis-desktop",
            Rule::Only(&["nemesis-plugin", "nemesis-utils"]),
        ),
        (
            "nemesis-guest",
            Rule::Only(&["nemesis-exec-protocol", "nemesis-utils"]),
        ),
        // (BUG-20270102-004) 心跳读 HEARTBEAT.md 改走 nemesis_utils::fsutil::
        // read_text_capped（读取上限家族规范单点），与 state/cron/devices/
        // loop/migrate 同形；utils 是基建叶，入白名单。
        (
            "nemesis-heartbeat",
            Rule::Only(&["nemesis-path", "nemesis-types", "nemesis-utils"]),
        ),
        (
            "nemesis-state",
            Rule::Only(&["nemesis-path", "nemesis-types", "nemesis-utils"]),
        ),
        (
            "nemesis-cron",
            Rule::Only(&["nemesis-taskstore", "nemesis-types", "nemesis-utils"]),
        ),
        (
            "nemesis-devices",
            Rule::Only(&["nemesis-types", "nemesis-utils"]),
        ),
        (
            "nemesis-loop",
            Rule::Only(&["nemesis-types", "nemesis-utils"]),
        ),
        (
            "nemesis-migrate",
            Rule::Only(&["nemesis-types", "nemesis-utils"]),
        ),
        (
            "nemesis-services",
            // 2026-12-02 off档批：Security 组件判定弃用 typed bool（serde
            // 缺省 true 无法区分「缺席/显式」，off 档会假绿）改走
            // nemesis-config 的 raw resolver 单点
            // （resolve_security_enabled_raw，bot_service::init_components）
            // ——服务层成为 config 消费者，与 browser/memory/skills 同形。
            Rule::Only(&["nemesis-config", "nemesis-types", "nemesis-utils"]),
        ),
        (
            "nemesis-memory",
            Rule::Only(&[
                "nemesis-config",
                "nemesis-plugin",
                "nemesis-types",
                "nemesis-utils",
            ]),
        ),
        (
            "nemesis-skills",
            Rule::Only(&[
                "nemesis-config",
                "nemesis-path",
                "nemesis-security",
                "nemesis-types",
                "nemesis-utils",
            ]),
        ),
        // ---- 功能层（引擎/产品子系统的多层组合）----
        (
            "nemesis-tools",
            Rule::Only(&[
                "nemesis-path",
                "nemesis-prompts",
                "nemesis-skills",
                "nemesis-types",
                "nemesis-utils",
            ]),
        ),
        (
            "nemesis-workflow-core",
            // BUG-20261210-011（2026-12-10）：seal.rs（环节封存）落盘锚点文件
            // 走 nemesis-path 的路径工具；1bb631268 引入依赖时漏登记本矩阵。
            Rule::Only(&[
                "nemesis-board",
                "nemesis-config",
                "nemesis-path",
                "nemesis-prompts",
                "nemesis-taskstore",
                "nemesis-utils",
            ]),
        ),
        (
            "nemesis-workflow",
            Rule::Only(&[
                "nemesis-config",
                "nemesis-data",
                "nemesis-prompts",
                "nemesis-providers",
                "nemesis-sandbox",
                "nemesis-security",
                "nemesis-taskstore",
                "nemesis-tools",
                "nemesis-utils",
            ]),
        ),
        (
            "nemesis-plugins-wasm",
            Rule::Only(&[
                "nemesis-config",
                "nemesis-connectors",
                "nemesis-path",
                "nemesis-security",
                "nemesis-types",
                "nemesis-utils",
            ]),
        ),
        (
            "nemesis-voice",
            Rule::Only(&["nemesis-channels", "nemesis-utils"]),
        ),
    ]
}

/// 读一个 crate 的 `[dependencies]` + `[target.*.dependencies]` 里的内部
/// 依赖（nemesis-*）。键名即依赖名；重命名依赖取 `package` 字段。
pub fn internal_deps(crate_dir: &Path) -> Vec<String> {
    let raw = match std::fs::read_to_string(crate_dir.join("Cargo.toml")) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let value: toml::Value = match toml::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    let mut collect = |table: &toml::Value| {
        if let Some(deps) = table.as_table() {
            for (key, val) in deps {
                let real = val
                    .get("package")
                    .and_then(|p| p.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| key.clone());
                if real.starts_with("nemesis-") {
                    out.push(real);
                }
            }
        }
    };

    if let Some(deps) = value.get("dependencies") {
        collect(deps);
    }
    if let Some(targets) = value.get("target").and_then(|t| t.as_table()) {
        for target in targets.values() {
            if let Some(deps) = target.get("dependencies") {
                collect(deps);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 解析 workspace 成员清单（根 Cargo.toml 的 [workspace].members）。
pub fn workspace_members(root: &Path) -> Vec<String> {
    let raw = match std::fs::read_to_string(root.join("Cargo.toml")) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let value: toml::Value = match toml::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    value
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// 解析 workspace 成员 → (package.name → crate 目录) 映射。evaluate 与
/// 覆盖完整性检查共用（单一真相源，BUG-20261202-034）。
fn crate_dirs(root: &Path) -> BTreeMap<String, PathBuf> {
    let members = workspace_members(root);
    // member 路径 → crate 目录（成员路径即相对 root 的目录）。
    let mut dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    for m in &members {
        let dir = root.join(m);
        if dir.join("Cargo.toml").is_file() {
            let name = std::fs::read_to_string(dir.join("Cargo.toml"))
                .ok()
                .and_then(|raw| {
                    toml::from_str::<toml::Value>(&raw).ok().and_then(|v| {
                        v.get("package")
                            .and_then(|p| p.get("name"))
                            .and_then(|n| n.as_str())
                            .map(|s| s.to_string())
                    })
                });
            if let Some(name) = name {
                dirs.insert(name, dir);
            }
        }
    }
    dirs
}

/// 门禁覆盖完整性（BUG-20261202-034）：返回 rules() 未覆盖的 workspace
/// 内部 crate（`nemesis-*` 前缀）。空 = 全覆盖。新增 crate 默认逃逸矩阵
/// 的守卫失明缺口由此闭死——新 crate 落地时本清单非空，测试红出提醒立规。
/// 非 nemesis-* 成员（nemesisbot 装配根、test-tools/* 测试工具）天然不在
/// 约束范围（依赖产品 crate 是其本职）。
pub fn uncovered_internal_crates(root: &Path) -> Vec<String> {
    let dirs = crate_dirs(root);
    let covered: std::collections::HashSet<&str> = rules().iter().map(|(n, _)| *n).collect();
    dirs.into_keys()
        .filter(|k| k.starts_with("nemesis-") && !covered.contains(k.as_str()))
        .collect()
}

/// 规则评审：返回 (crate, 规则名, 违规明细) 列表；空 = 全绿。
pub fn evaluate(root: &Path) -> Vec<String> {
    let dirs = crate_dirs(root);

    let mut violations = Vec::new();
    for (crate_name, rule) in rules() {
        let Some(dir) = dirs.get(crate_name) else {
            violations.push(format!(
                "[R?] crate '{crate_name}' 不在 workspace（规则引用了不存在的 crate）"
            ));
            continue;
        };
        let deps = internal_deps(dir);
        match rule {
            Rule::ZeroInternal => {
                if !deps.is_empty() {
                    violations.push(format!("[R1] {crate_name} 必须零内部依赖，实际：{deps:?}"));
                }
            }
            Rule::Only(allowed) => {
                for d in &deps {
                    if !allowed.contains(&d.as_str()) {
                        violations.push(format!(
                            "[R] {crate_name} 依赖了白名单外的内部 crate '{d}'（白名单：{allowed:?}）"
                        ));
                    }
                }
            }
            Rule::Forbidden(banned) => {
                for d in &deps {
                    if banned.contains(&d.as_str()) {
                        violations.push(format!(
                            "[R] {crate_name} 依赖了被禁止的内部 crate '{d}'（黑名单：{banned:?}）"
                        ));
                    }
                }
            }
        }
    }
    violations
}

#[cfg(test)]
mod tests;
