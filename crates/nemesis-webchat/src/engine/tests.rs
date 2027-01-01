//! engine 纯函数面测试（独立文件；生产文件只留 `#[cfg(test)] mod tests;`）。
//!
//! 浏览器驱动路径不进单测（活体归 M2 真站实测）；这里钉住：TurnOutput
//! 语义、deliver 投递纪律（空串不投 / Rewrite 透传）、Engine 构造与适配
//! 器查找面。

use std::path::PathBuf;

use super::{TurnOutput, deliver};
use crate::adapter::load_adapters;
use crate::config::WebChatConfig;
use crate::emitter::Tick;

#[test]
fn turn_output_defaults_shape() {
    let done = TurnOutput {
        content: "答案".to_string(),
        interrupted: false,
        rewritten: false,
    };
    assert_eq!(done.content, "答案");
    assert!(!done.interrupted);
    assert!(!done.rewritten);
    let partial = TurnOutput {
        content: "部分".to_string(),
        interrupted: true,
        rewritten: false,
    };
    assert!(partial.interrupted, "墙钟到顶 = interrupted 语义");
}

#[test]
fn deliver_appends_nonempty_only() {
    let mut got: Vec<String> = Vec::new();
    deliver(
        &mut |s: &str| got.push(s.to_string()),
        Tick::Append("abc".into()),
    );
    assert_eq!(got, vec!["abc".to_string()]);
    // 空串不投（消费者侧不会收到空 delta 帧）。
    deliver(
        &mut |s: &str| got.push(s.to_string()),
        Tick::Append(String::new()),
    );
    assert_eq!(got.len(), 1);
}

#[test]
fn deliver_rewrite_passes_through_and_none_silent() {
    let mut got: Vec<String> = Vec::new();
    deliver(&mut |s: &str| got.push(s.to_string()), Tick::None);
    assert!(got.is_empty(), "None = 无投递");
    deliver(
        &mut |s: &str| got.push(s.to_string()),
        Tick::Rewrite("重写文本".into()),
    );
    assert_eq!(got, vec!["重写文本".to_string()]);
    // 重写空串同样不投。
    deliver(
        &mut |s: &str| got.push(s.to_string()),
        Tick::Rewrite(String::new()),
    );
    assert_eq!(got.len(), 1);
}

#[test]
fn engine_constructs_with_builtin_adapter_surface() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let cfg = WebChatConfig::default();
    let engine = super::Engine::new(&PathBuf::from("Z:/wc-test-home"), cfg, adapters);
    // 站点面：deepseek 在册，按字典序。
    assert_eq!(engine.adapter_ids(), vec!["deepseek".to_string()]);
    let spec = engine.adapter("deepseek").expect("deepseek 在册");
    assert_eq!(spec.site.id, "deepseek");
    assert!(engine.adapter("nope").is_none());
    // 引擎配置投影：稳定窗默认 1000ms（Emitter 构造参数同源）。
    assert_eq!(engine.cfg.turn.stable_ms, 1000);
    assert_eq!(engine.cfg.turn.ready_timeout_ms, 30_000);
}

#[test]
fn resolve_site_variant_explicit_and_bare_forms() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let engine = super::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        WebChatConfig::default(),
        adapters,
    );

    // 显式变体形态（缺省形态变体）。
    let (site, variant) = engine
        .resolve_site_variant("webchat/deepseek-chat")
        .unwrap();
    assert_eq!((site.as_str(), variant.as_str()), ("deepseek", "chat"));
    // 裸站点别名 → 适配器 default 变体（deepseek.chat default=true）。
    let (site, variant) = engine.resolve_site_variant("webchat/deepseek").unwrap();
    assert_eq!((site.as_str(), variant.as_str()), ("deepseek", "chat"));
    // 不带 webchat/ 前缀的形态同样可解析（进程内 lane 宽容入口）。
    let (site, variant) = engine.resolve_site_variant("deepseek-chat").unwrap();
    assert_eq!((site.as_str(), variant.as_str()), ("deepseek", "chat"));
}

#[test]
fn resolve_site_variant_unknown_site_lists_available() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let engine = super::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        WebChatConfig::default(),
        adapters,
    );
    // 未知站点（带前缀 / 裸）报错点名未知 + 列可用清单；空名形态只列清单。
    for m in ["webchat/nope-chat", "webchat/nope"] {
        let err = engine
            .resolve_site_variant(m)
            .expect_err("未知站点必须报错");
        let msg = format!("{err}");
        assert!(msg.contains("deepseek"), "错误须列可用站点: {msg}");
        assert!(msg.contains("nope"), "错误须点名未知站点: {msg}");
    }
    for m in ["webchat/", ""] {
        let err = engine.resolve_site_variant(m).expect_err("空名必须报错");
        let msg = format!("{err}");
        assert!(msg.contains("deepseek"), "错误须列可用站点: {msg}");
    }
}

#[test]
fn resolve_site_variant_unroutable_variant_action_required() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let engine = super::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        WebChatConfig::default(),
        adapters,
    );
    // reasoner 在册但不可路由（无 toggle 未声明 default）→ action_required 带校准指引。
    let err = engine
        .resolve_site_variant("webchat/deepseek-reasoner")
        .expect_err("不可路由变体必须报错");
    let msg = format!("{err}");
    assert!(msg.contains("toggle"), "报错须带校准指引: {msg}");
    // 变体不在册（slug 合法但表里没有）→ bad_request。
    let err = engine
        .resolve_site_variant("webchat/deepseek-novariant")
        .expect_err("不在册变体必须报错");
    let msg = format!("{err}");
    assert!(msg.contains("chat"), "报错须列在册变体: {msg}");
}

#[test]
fn resolve_site_variant_config_default_variant_wins_when_routable() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let mut cfg = WebChatConfig::default();
    // config 显式缺省须可路由：chat 在册可路由 → 裸别名路由到 chat。
    cfg.sites.insert(
        "deepseek".to_string(),
        crate::config::SiteConfig {
            enabled: true,
            default_variant: "chat".to_string(),
        },
    );
    let engine = super::Engine::new(&PathBuf::from("Z:/wc-test-home"), cfg, adapters);
    let (site, variant) = engine.resolve_site_variant("webchat/deepseek").unwrap();
    assert_eq!((site.as_str(), variant.as_str()), ("deepseek", "chat"));
}

#[test]
fn resolve_site_variant_config_default_variant_unroutable_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let mut cfg = WebChatConfig::default();
    // config 显式缺省指向不可路由变体 → 拒绝（gateway assemble 同款校验）。
    cfg.sites.insert(
        "deepseek".to_string(),
        crate::config::SiteConfig {
            enabled: true,
            default_variant: "reasoner".to_string(),
        },
    );
    let engine = super::Engine::new(&PathBuf::from("Z:/wc-test-home"), cfg, adapters);
    let err = engine
        .resolve_site_variant("webchat/deepseek")
        .expect_err("config 缺省不可路由必须报错");
    let msg = format!("{err}");
    assert!(
        msg.contains("default_variant"),
        "报错须点名 config 键: {msg}"
    );
}

#[test]
fn list_sites_projection_shape() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let engine = super::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        WebChatConfig::default(),
        adapters,
    );
    let sites = engine.list_sites();
    assert_eq!(sites.len(), 1);
    let s = &sites[0];
    assert_eq!(s.id, "deepseek");
    assert!(!s.name.is_empty());
    // WebChatConfig::default() 预置 deepseek enabled=true（独立网关首跑
    // 体验同款）——config.toml 落盘后由用户开关管理。
    assert!(s.enabled);
    // 可路由变体只有 chat（reasoner 未校准不可路由）。
    assert_eq!(s.routable_variants, vec!["chat".to_string()]);
    assert_eq!(s.default_variant, "chat");
    assert_eq!(s.model_ids, vec!["webchat/deepseek-chat".to_string()]);
}

/// BUG-20261218-004 回归锁：多变体站点 config 手写 default_variant 指向
/// 不可路由变体（reasoner 在册但未校准）——广告面投影必须回落适配器有效
/// 缺省（chat），不得照搬不可路由名。此前盲信照搬使 enable_site 经
/// default_model_id 推荐 `webchat/deepseek-reasoner`（∉ model_ids），WSAPI
/// enable 在 upsert 后 set_default 报「model not found」确定性死锁，且
/// config.toml enabled=true 已写盘成半状态。路由面（resolve/assemble）的
/// loud 拒绝语义不受本修复影响（各自有专属回归锁）。
#[test]
fn list_sites_config_default_variant_unroutable_falls_back_bug20261218_004() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let mut cfg = WebChatConfig::default();
    cfg.sites.insert(
        "deepseek".to_string(),
        crate::config::SiteConfig {
            enabled: true,
            default_variant: "reasoner".to_string(),
        },
    );
    let engine = super::Engine::new(&PathBuf::from("Z:/wc-test-home"), cfg, adapters);
    let sites = engine.list_sites();
    assert_eq!(sites.len(), 1);
    let s = &sites[0];
    // 投影收敛到可路由缺省——default_model_id 推荐恒 ∈ model_ids。
    assert_eq!(
        s.default_variant, "chat",
        "不可路由 config 缺省必须回落适配器缺省"
    );
    assert_eq!(s.routable_variants, vec!["chat".to_string()]);
    assert_eq!(
        s.default_variant, s.routable_variants[0],
        "投影缺省必须 ∈ routable（广告面收敛不变量）"
    );
    // model_ids 只含可路由形态——修复前 default_model_id 推荐会落在
    // model_ids 之外触发 set_default not found 死锁。
    assert!(!s.model_ids.is_empty());
    assert!(
        s.model_ids
            .iter()
            .all(|id| id.starts_with(&format!("webchat/{}-", s.id)))
    );
}

#[tokio::test]
async fn probe_login_unknown_site_is_unknown_not_error() {
    let dir = tempfile::tempdir().unwrap();
    let adapters = load_adapters(dir.path()).expect("内置 deepseek 必装载");
    let engine = super::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        WebChatConfig::default(),
        adapters,
    );
    // 未知站点 = Unknown（探针绝不炸调用方）；不触浏览器路径。
    match engine.probe_login("nope").await {
        super::LoginState::Unknown(msg) => {
            assert!(msg.contains("deepseek"), "Unknown 须带可用站点: {msg}");
        }
        other => panic!("未知站点应得 Unknown，实得 {other:?}"),
    }
}

/// BUG-20261212-033 回归锁：单变体站点（空变体表）裸形态必须可解析——
/// gateway assemble 对同形态放行（裸路由 variant=""）、list_sites/
/// enable_site 也以裸形态作为单变体站点的 model id 投影。旧实现
/// default_variant_id()/routable.first() 双 None → 400「无可路由变体」
/// （进程内 lane 对自己广告的形态报错——lane 分歧）。config 显式缺省
/// 对单变体站点不参与（assemble 同源——无可切变体）。
#[test]
fn resolve_site_variant_bare_form_single_variant_site() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("single.toml"),
        r#"
[site]
id = "single"
name = "单变体站"
url = "https://chat.example.com/"

[input]
selector = "textarea#in"

[send]
enter_to_send = true

[completion]

[reply]
selector = "div.msg"

[new_chat]
navigate_url = "https://chat.example.com/"

[challenge]
selectors = "input[type='password']"
hint = "请先登录"
"#,
    )
    .unwrap();
    let engine = super::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        WebChatConfig::default(),
        load_adapters(dir.path()).expect("装载"),
    );
    let (site, variant) = engine.resolve_site_variant("webchat/single").unwrap();
    assert_eq!((site.as_str(), variant.as_str()), ("single", ""));
    // 无前缀形态同判（进程内 lane 宽容入口）。
    let (site, variant) = engine.resolve_site_variant("single").unwrap();
    assert_eq!((site.as_str(), variant.as_str()), ("single", ""));
    // config 显式缺省对单变体站点不参与（assemble 同源）——指向任意名
    // 都不拒、路由到缺省形态。
    let mut cfg = WebChatConfig::default();
    cfg.sites.insert(
        "single".to_string(),
        crate::config::SiteConfig {
            enabled: true,
            default_variant: "nonexistent".to_string(),
        },
    );
    let engine2 = super::Engine::new(
        &PathBuf::from("Z:/wc-test-home"),
        cfg,
        load_adapters(dir.path()).expect("装载"),
    );
    let (site, variant) = engine2.resolve_site_variant("webchat/single").unwrap();
    assert_eq!((site.as_str(), variant.as_str()), ("single", ""));
    // BUG-20261212-035：广告面同源收敛——config 手写 default_variant 时
    // list_sites 投影恒空串（enable_site 据此推荐裸形态 model id，独立
    // 网关同形态放行）。旧实现投影 config 值 → 推荐变体形态 → 网关 400。
    let briefs = engine2.list_sites();
    let brief = briefs
        .iter()
        .find(|b| b.id == "single")
        .expect("single 在册");
    assert_eq!(brief.default_variant, "", "单变体站点缺省变体投影恒空串");
    assert_eq!(brief.model_ids, vec!["webchat/single".to_string()]);
}

#[test]
fn eval_failure_classifies_upstream_bug20261218_003() {
    // 求值失败必须归 Upstream(502) 族而非 Internal(500)：error.rs 分类学
    // 明列「求值异常」属 CDP 瞬时故障族；进程内 provider 的 Upstream→
    // Unknown 不可重试特例（非幂等 turn 防重复发送根修）依赖此分类罩住
    // 后发送期求值熔断——旧 inline internal 分类让该路径落 500 Overloaded
    // 可重试 → agent loop 重试 = 站点重复发送。回退到 internal 此钉即红。
    let e = super::eval_failure("CDP session closed");
    assert_eq!(
        e.kind,
        crate::error::ErrorKind::Upstream,
        "求值失败属 Upstream 族"
    );
    assert_eq!(e.kind.status(), 502);
    assert!(
        e.message.starts_with("evaluate: "),
        "reason 前缀保持现场（provider 侧 Unknown 投影携带原因直达用户）"
    );
    // 对照：真 Internal 面（spawn 后不变式违例族）不受本修复影响。
    let internal = crate::error::WebChatError::internal("DevToolsActivePort 缺失");
    assert_eq!(internal.kind, crate::error::ErrorKind::Internal);
    assert_eq!(internal.kind.status(), 500);
}

/// BUG-20261220-006 回归锁：页面 JS 异常（CDP 响应带 exceptionDetails）
/// 必须诚实失败（502 Upstream 进 eval_fail_streak 熔断），不得吞成空串
/// Ok——空快照把 JS 故障伪装成「首字超窗/输入框未出现/输入注入未生效」
/// 403 误诊，且完成等待期已投递内容被空快照清零（last_text="" 覆写 +
/// 假 REWRITE_NOTE + 墙钟终局空 content）。家族基准：nemesis-browser
/// driver::eval_result_value 与 nemesis-guest browser 同款纪律。
#[test]
fn eval_exception_details_is_failure_not_empty_ok_bug20261220_006() {
    // description 优先形态（DOM 操作抛错最常见）。
    let thrown = serde_json::json!({
        "result": { "type": "object", "subtype": "error" },
        "exceptionDetails": {
            "exceptionId": 1,
            "text": "Uncaught",
            "exception": {
                "type": "object",
                "subtype": "error",
                "description": "TypeError: Cannot read properties of undefined (reading 'call')"
            }
        }
    });
    let err = super::parse_eval_outcome(&thrown).unwrap_err();
    assert_eq!(
        err.kind,
        crate::error::ErrorKind::Upstream,
        "求值异常 = 驱动类失败，502 族"
    );
    assert_eq!(err.kind.status(), 502);
    assert!(
        err.message.contains("页面 JS 异常"),
        "错误须点名异常面: {}",
        err.message
    );
    assert!(
        err.message
            .contains("TypeError: Cannot read properties of undefined"),
        "exception.description 优先提取: {}",
        err.message
    );
    // details[0].text 回落（无 description 形态，老协议/语法错误）。
    let fallback = serde_json::json!({
        "result": { "type": "object", "subtype": "error" },
        "exceptionDetails": {
            "text": "Uncaught",
            "exception": { "details": [ { "text": "SyntaxError: Unexpected token" } ] }
        }
    });
    let err2 = super::parse_eval_outcome(&fallback).unwrap_err();
    assert!(
        err2.message.contains("SyntaxError: Unexpected token"),
        "details[0].text 回落: {}",
        err2.message
    );
}

/// 正常路径不回归：串结果原样透传（snapshot/mark/set_input 的
/// JSON.stringify 契约）；undefined 结果（无 value 无异常）保持空 Ok
/// 宽容（契约外但非异常）。
#[test]
fn eval_outcome_normal_string_and_valueless_ok_unchanged() {
    let ok = serde_json::json!({ "result": { "type": "string", "value": "{\"text\":\"hi\"}" } });
    assert_eq!(super::parse_eval_outcome(&ok).unwrap(), "{\"text\":\"hi\"}");
    let undef = serde_json::json!({ "result": { "type": "undefined" } });
    assert_eq!(super::parse_eval_outcome(&undef).unwrap(), "");
}

// BUG-20270101-017：SelectorList 候选契约的 act 消费面（click + Enter 键
// 焦点）必须按序逐候选试、首个命中即用——此前 6 个位点只试首候选，适配
// 器文档承诺的「站点改版旧选择器兜底」在非 JS 求值面失效（数组第二候选
// 永远轮不到，turn 直接 403/502 死，尽管可用选择器就在配置里）。
#[tokio::test]
async fn act_first_hit_iterates_candidates_first_hit_wins_bug20270101_017() {
    let tried = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = tried.clone();
    let res = super::act_first_hit(&["new".to_string(), "old".to_string()], |sel| {
        let log = log.clone();
        async move {
            log.borrow_mut().push(sel.clone());
            if sel == "old" {
                Ok(())
            } else {
                Err(format!("未找到元素: {sel}"))
            }
        }
    })
    .await;
    assert!(res.is_ok(), "首候选未命中后次候选命中应成功: {res:?}");
    assert_eq!(*tried.borrow(), vec!["new".to_string(), "old".to_string()]);
}

#[tokio::test]
async fn act_first_hit_all_miss_reports_full_candidate_list_bug20270101_017() {
    let tried = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = tried.clone();
    let res = super::act_first_hit(&["a".to_string(), "b".to_string()], |sel| {
        let log = log.clone();
        async move {
            log.borrow_mut().push(sel.clone());
            Err::<(), _>(format!("未找到元素: {sel}"))
        }
    })
    .await;
    let err = res.unwrap_err();
    assert!(
        err.contains('a') && err.contains('b'),
        "全败错误现场须携带完整候选清单: {err}"
    );
    assert_eq!(tried.borrow().len(), 2, "全部候选都须试过（不只首候选）");
}

#[tokio::test]
async fn act_first_hit_first_hit_stops_iteration_bug20270101_017() {
    let tried = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = tried.clone();
    let res = super::act_first_hit(&["one".to_string(), "two".to_string()], |sel| {
        let log = log.clone();
        async move {
            log.borrow_mut().push(sel.clone());
            Ok(())
        }
    })
    .await;
    assert!(res.is_ok());
    assert_eq!(
        *tried.borrow(),
        vec!["one".to_string()],
        "首候选命中即停，不继续点后续候选"
    );
}
