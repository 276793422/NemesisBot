//! R3980 审计轴（BUG-20261204-044 漂移家族）：serde 缺省多路一致性回归网。
//!
//! 容器级 `#[serde(default)]` 的合同 = 缺键反序列化（serde 路：字段级
//! 命名 fn / 类型 Default）必须与 `Default::default()`（typed 路：
//! 手写 impl / derive）产出完全一致。两路都调同一组命名缺省函数时天然
//! 同源（agents.rs 手写 Default 即此 pattern）；任何一侧漂移（手写
//! Default 硬编码另一值、derive 零值 vs 命名 fn 非零值）本网即红。
//!
//! 覆盖：nemesis-config 全部容器级 `#[serde(default)]` 结构体（79 个），
//! 以及顶层 `Config`（Default derive + 全字段可缺席，同合同）。
//! 边界：`#[serde(skip)]` 字段不进序列化面，本网不覆盖；运行时缺键
//! 裁决路（如 `resolve_executor_enabled` 按安全级别裁决）是文档化
//! 的刻意第三路，不属于本网断言面。字段级 `#[serde(default)]` 的
//! 数据结构（AgentBinding/BindingMatch/PeerMatch/Rule 等，无容器
//! 属性、无 Default 语义）不在本合同内。

use super::*;
use serde::de::DeserializeOwned;

/// 找出两棵 JSON 树的第一处差异路径（诊断定位用）。
fn first_diff(path: &str, a: &serde_json::Value, b: &serde_json::Value) -> Option<String> {
    match (a, b) {
        (serde_json::Value::Object(ma), serde_json::Value::Object(mb)) => {
            let mut keys: Vec<&String> = ma.keys().collect();
            keys.extend(mb.keys());
            keys.sort();
            keys.dedup();
            for k in keys {
                let va = ma.get(k).unwrap_or(&serde_json::Value::Null);
                let vb = mb.get(k).unwrap_or(&serde_json::Value::Null);
                let p = format!("{path}.{k}");
                if va != vb {
                    if let Some(d) = first_diff(&p, va, vb) {
                        return Some(d);
                    }
                    return Some(format!("{p}: serde路={va} vs default路={vb}"));
                }
            }
            None
        }
        (serde_json::Value::Array(aa), serde_json::Value::Array(ab)) => {
            for (i, (va, vb)) in aa.iter().zip(ab.iter()).enumerate() {
                if va != vb {
                    let p = format!("{path}[{i}]");
                    if let Some(d) = first_diff(&p, va, vb) {
                        return Some(d);
                    }
                    return Some(format!("{p}: serde路={va} vs default路={vb}"));
                }
            }
            if aa.len() != ab.len() {
                return Some(format!("{path}: 长度 {} vs {}", aa.len(), ab.len()));
            }
            None
        }
        _ if a != b => Some(format!("{path}: serde路={a} vs default路={b}")),
        _ => None,
    }
}

/// 单结构体一致性断言：`{{}}` 反序列化必须序列化回与 `T::default()`
/// 相同的 JSON。serde_json::Map 是 BTreeMap（键序确定），比较无序敏感。
fn net<T: DeserializeOwned + Default + serde::Serialize>() -> std::result::Result<(), String> {
    let name = std::any::type_name::<T>();
    let deserialized: T = serde_json::from_str("{}")
        .map_err(|e| format!("{name}: 空对象反序列化失败（容器 serde(default) 合同破坏）: {e}"))?;
    let va = serde_json::to_value(&deserialized)
        .map_err(|e| format!("{name}: serde 路序列化失败: {e}"))?;
    let vb = serde_json::to_value(T::default())
        .map_err(|e| format!("{name}: default 路序列化失败: {e}"))?;
    if va != vb {
        let d = first_diff("", &va, &vb).unwrap_or_default();
        return Err(format!("{name}: 缺键反序列化 != Default::default() —— {d}"));
    }
    Ok(())
}

#[test]
fn container_serde_default_matches_default_impl() {
    let mut failures: Vec<String> = Vec::new();
    macro_rules! net_for {
        ($($t:ty),* $(,)?) => {
            $(if let Err(e) = net::<$t>() { failures.push(e); })*
        };
    }
    net_for!(
        // 顶层（Config 非容器 default 但全字段可缺席，同一合同）。
        Config,
        // crate 根 pub mod。
        commands::CommandsConfig,
        PluginsHostConfig,
        proxy_file::ProxyFileConfig,
        proxy_keys_file::ProxyKeysFile,
        // sections::agents（pub use 提升至 crate 根）。
        ClaudeCodeToolConfig,
        // sections::board。
        BoardFlagConfig,
        BoardNotifyConfig,
        BoardRelayConfig,
        BoardAttendanceConfig,
        BoardWorkerConfig,
        BoardToolTrimConfig,
        BoardReplanConfig,
        BoardReviewConfig,
        BoardBudgetConfig,
        BoardArchiveConfig,
        BoardDossierConfig,
        BoardPlanConfig,
        BoardUnavailableConfig,
        BoardDiscussionConfig,
        BoardBackupConfig,
        // sections::channels。
        WhatsAppConfig,
        IrcConfig,
        MastodonConfig,
        BlueskyConfig,
        MqttConfig,
        WeChatConfig,
        EmailConfig,
        // sections::executor。
        ExecutorPersistentConfig,
        VmImageConfig,
        VmResourceConfig,
        VmGcConfig,
        // sections::misc。
        CheckpointConfig,
        CheckpointGcConfig,
        ZiweiConfig,
        ConnectorsConfig,
        ConnectorsScriptConfig,
        ConnectorsFinanceConfig,
        SkinsPolicy,
        BridgeConfig,
        BridgeServerConfig,
        BridgeClientConfig,
        TerminalConfig,
        SessionErrorConfig,
        BrowserConfig,
        GoalsConfig,
        WorkflowRuntimeConfig,
        LogsTtlConfig,
        ProjectsConfig,
        UsageBudgetConfig,
        UsageConfig,
        AssetsConfig,
        CaptureConfig,
        HealthFlagConfig,
        DiskWatermarkConfig,
        ChatScanConfig,
        RateLimitConfig,
        SecurityAlertsConfig,
        AlertRuleConfig,
        ClusterFlagConfig,
        MemoryFlagConfig,
        // sections::models。
        ToolsConfig,
        MessageToolsConfig,
        ImageGenConfig,
        BraveConfig,
        // DuckDuckGoConfig 刻意**排除**出本网：enabled 双路径分歧是
        // models.rs 文档化的产品语义（段缺席 → 字段类型 Default impl =
        // false，与出厂模板显式 `{enabled: false}` 一致；段在场但 enabled
        // 缺席 → 字段级 default_true = 用户主动配置该段=想启用——DDG
        // 无需 API key，写段即意图）。三态语义由下方专属规格测试钉死。
        // sections::scanner。
        EngineState,
        // sections::security。
        ApprovalsConfig,
        SignatureLayerConfig,
        SecurityLayerConfig,
        DLPLayerConfig,
        FileSecurityRules,
        DirectorySecurityRules,
        ProcessSecurityRules,
        NetworkSecurityRules,
        HardwareSecurityRules,
        RegistrySecurityRules,
        // sections::skills_mcp。
        SkillsClawHubConfig,
        SkillsModelScopeConfig,
    );
    assert!(
        failures.is_empty(),
        "serde 缺省多路漂移（{} 处）——缺键反序列化与 Default::default() 不一致：\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// DuckDuckGoConfig enabled 三态语义规格测试（models.rs 排除注记的
/// 可执行形态）：任何一侧被「顺手收敛」都会翻转其中一路的产品默认，
/// 本测试即红并指向 models.rs 的排除注记。
#[test]
fn duckduckgo_enabled_three_state_semantics_is_deliberate() {
    // 态一：段整体缺席（`{}` → tools/web 字段级 serde(default) → 字段
    // 类型 Default impl）= false——与出厂模板显式 `{enabled: false}` 一致。
    let cfg: Config = serde_json::from_str("{}").expect("empty config parses");
    assert!(
        !cfg.tools.web.duckduckgo.enabled,
        "段缺席必须落 Default impl 的 false（出厂模板同值）；若本断言变红说明 Default 语义被翻转"
    );
    // 态二：段在场但 enabled 缺席 = 字段级 default_true——用户主动配置
    // 该段 = 想启用（DDG 无需 API key，写段即意图）。
    let cfg: Config = serde_json::from_str(r#"{"tools":{"web":{"duckduckgo":{}}}}"#)
        .expect("duckduckgo empty section parses");
    assert!(
        cfg.tools.web.duckduckgo.enabled,
        "段在场 enabled 缺席必须落字段级 true（主动配置=想启用）；若本断言变红说明字段级缺省被翻转"
    );
    // 态三：显式 false = 用户主动关（优先于一切缺省）。
    let cfg: Config = serde_json::from_str(r#"{"tools":{"web":{"duckduckgo":{"enabled":false}}}}"#)
        .expect("duckduckgo explicit false parses");
    assert!(!cfg.tools.web.duckduckgo.enabled, "显式 false 必须保真");
    // 配套：max_results 双路径已收敛（BUG-20261121-003），两路同值 5。
    let from_empty: DuckDuckGoConfig = serde_json::from_str("{}").expect("parses");
    assert_eq!(
        from_empty.max_results,
        DuckDuckGoConfig::default().max_results
    );
    assert_eq!(from_empty.max_results, 5);
}
