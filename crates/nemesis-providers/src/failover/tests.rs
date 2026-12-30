use super::*;

#[test]
fn test_retriable_errors() {
    let err = FailoverError::RateLimit {
        provider: "openai".to_string(),
        model: "gpt-4".to_string(),
        retry_after: None,
    };
    assert!(err.is_retriable());
    assert_eq!(err.reason(), FailoverReason::RateLimit);

    let err = FailoverError::Auth {
        provider: "openai".to_string(),
        model: "gpt-4".to_string(),
        status: 401,
    };
    assert!(!err.is_retriable());
}

#[test]
fn test_from_status() {
    let err = FailoverError::from_status("openai", "gpt-4", 401, "unauthorized", None);
    assert!(matches!(err, FailoverError::Auth { .. }));

    let err = FailoverError::from_status("openai", "gpt-4", 429, "slow down", None);
    assert!(matches!(err, FailoverError::RateLimit { .. }));

    let err = FailoverError::from_status("openai", "gpt-4", 503, "overloaded", None);
    assert!(matches!(err, FailoverError::Overloaded { .. }));

    // 500 必须归 Overloaded（可重试可轮转）——与
    // llm_error_class::class_by_status 同口径（统一定义委托）。
    let err = FailoverError::from_status("openai", "gpt-4", 500, "internal error", None);
    assert!(matches!(err, FailoverError::Overloaded { .. }));
}

/// 对齐锁：`from_status` 的状态码→类别映射必须与
/// `llm_error_class::class_by_status` 一致。此前本表只认 502/503，
/// 408/500/521-524/529 落 Unknown 非 retriable——fallback 链/router 的
/// 轮转判据是 `is_retriable`，主级间歇 500 类故障时永不轮转（loop 侧
/// 补 "status 500" transient 词表时明确「同口径」意图，
/// 结构化路径漏对齐；文本分类路径同 crate 内测试早已钉 500 → Overloaded）。
#[test]
fn test_from_status_aligns_with_class_by_status() {
    // 可重试族：Timeout（408 / 504 Gateway Timeout）。
    for status in [408u16, 504] {
        let err = FailoverError::from_status("p", "m", status, "t", None);
        assert!(
            matches!(err, FailoverError::Timeout { .. }),
            "status {status} should map to Timeout, got {err:?}"
        );
        assert!(err.is_retriable(), "status {status} must be retriable");
    }
    // 可重试族：Overloaded（500/502/503/521-524/529），状态码随错误携带。
    for status in [500u16, 502, 503, 521, 522, 523, 524, 529] {
        let err = FailoverError::from_status("p", "m", status, "boom", None);
        assert!(
            matches!(err, FailoverError::Overloaded { status: s, .. } if s == status),
            "status {status} should map to Overloaded, got {err:?}"
        );
        assert!(err.is_retriable(), "status {status} must be retriable");
    }
    // 不可重试族保持原形态：400/404 → Unknown（400 在 class_by_status 归
    // Format，两类均不可重试；"status N: {body}" message 形态是 loop 侧
    // is_context_error 词表的消费面，不做无行为收益的变体迁移）。
    for status in [400u16, 404] {
        let err = FailoverError::from_status("p", "m", status, "nope", None);
        assert!(matches!(err, FailoverError::Unknown { .. }), "{err:?}");
        assert!(
            !err.is_retriable(),
            "status {status} must stay non-retriable"
        );
    }
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_retriable_timeout() {
    let err = FailoverError::Timeout {
        provider: "openai".to_string(),
        model: "gpt-4".to_string(),
    };
    assert!(err.is_retriable());
    assert_eq!(err.reason(), FailoverReason::Timeout);
}

#[test]
fn test_retriable_overloaded() {
    let err = FailoverError::Overloaded {
        provider: "openai".to_string(),
        status: 502,
    };
    assert!(err.is_retriable());
    assert_eq!(err.reason(), FailoverReason::Overloaded);
}

#[test]
fn test_not_retriable_billing() {
    let err = FailoverError::Billing {
        provider: "openai".to_string(),
    };
    assert!(!err.is_retriable());
    assert_eq!(err.reason(), FailoverReason::Billing);
}

#[test]
fn test_not_retriable_format() {
    let err = FailoverError::Format {
        provider: "openai".to_string(),
        message: "bad format".to_string(),
    };
    assert!(!err.is_retriable());
    assert_eq!(err.reason(), FailoverReason::Format);
}

#[test]
fn test_not_retriable_unknown() {
    let err = FailoverError::Unknown {
        provider: "openai".to_string(),
        message: "something weird".to_string(),
    };
    assert!(!err.is_retriable());
    assert_eq!(err.reason(), FailoverReason::Unknown);
}

#[test]
fn test_connect_error_unknown_is_retriable() {
    // 诚实化配套：transport_error 的连接失败落 Unknown，但
    // fallback 链/路由的轮转判据是 is_retriable——前缀必须算 retriable
    // （此前伪装 Timeout 时恒 true，不补 = 主端点连不上不再故障转移）。
    let err = FailoverError::Unknown {
        provider: "codex".to_string(),
        message: "connect error (model gpt-x): error sending request".to_string(),
    };
    assert!(err.is_retriable(), "connect error must be retriable");
    // 其余 Unknown 维持不可重试。
    assert!(
        !FailoverError::Unknown {
            provider: "openai".to_string(),
            message: "status 500: boom".to_string(),
        }
        .is_retriable()
    );
}

#[test]
fn test_body_limit_unknown_is_retriable() {
    // BUG-20261115-024 配套：成功体超帽（body_cap）落 Unknown，带
    // "response body exceeds limit" 前缀锚——端点失控/恶意是端点问题，
    // fallback 链必须照常轮转（坏端点换下一家，对齐 connect error 同门）。
    let err = FailoverError::Unknown {
        provider: "anthropic".to_string(),
        message: "response body exceeds limit (model claude-x): >67108864 bytes; aborted mid-read"
            .to_string(),
    };
    assert!(err.is_retriable(), "body-limit unknown must be retriable");
}

#[test]
fn test_from_status_401() {
    let err = FailoverError::from_status("anthropic", "claude-3", 401, "bad key", None);
    assert!(matches!(err, FailoverError::Auth { status: 401, .. }));
}

#[test]
fn test_from_status_403() {
    // BUG-20261123-012：403 与 401 分家——Forbidden（已认证但被拒）。
    let body = "this content was flagged per our content policy";
    let err = FailoverError::from_status("anthropic", "claude-3", 403, body, None);
    match &err {
        FailoverError::Forbidden {
            provider,
            model,
            status,
            message,
        } => {
            assert_eq!(provider, "anthropic");
            assert_eq!(model, "claude-3");
            assert_eq!(*status, 403);
            assert_eq!(
                message, body,
                "body 摘要随 message 携带（用户终局文案唯一真实拒绝原因）"
            );
        }
        other => panic!("403 应归 Forbidden，实际 {other:?}"),
    }
    assert!(!err.is_retriable(), "403 重放必然再拒，不可重试/不轮转");
    assert_eq!(err.reason(), FailoverReason::Forbidden);
}

#[test]
fn test_from_status_403_body_capped_at_600() {
    // Forbidden body 摘要 600 字符（其余臂维持 200——403 body 是用户终局
    // 文案里唯一的真实拒绝原因，Daybreak flag 原文实测超 200）。
    let long_body = "x".repeat(1500);
    let err = FailoverError::from_status("openai", "m", 403, &long_body, None);
    match err {
        FailoverError::Forbidden { message, .. } => {
            assert_eq!(message.chars().count(), 600);
        }
        other => panic!("403 应归 Forbidden，实际 {other:?}"),
    }
    // 401 Auth 臂无 body 槽位（既有形态零变化）。
    let err = FailoverError::from_status("openai", "m", 401, &long_body, None);
    assert!(matches!(err, FailoverError::Auth { status: 401, .. }));
}

#[test]
fn test_from_status_402() {
    let err = FailoverError::from_status("openai", "gpt-4", 402, "payment required", None);
    assert!(matches!(err, FailoverError::Billing { .. }));
}

#[test]
fn test_from_status_502() {
    let err = FailoverError::from_status("openai", "gpt-4", 502, "bad gateway", None);
    assert!(matches!(err, FailoverError::Overloaded { .. }));
}

#[test]
fn test_from_status_400() {
    let err = FailoverError::from_status("openai", "gpt-4", 400, "bad request", None);
    assert!(matches!(err, FailoverError::Unknown { .. }));
}

#[test]
fn test_from_status_404() {
    let err = FailoverError::from_status("openai", "gpt-4", 404, "not found", None);
    assert!(matches!(err, FailoverError::Unknown { .. }));
}

#[test]
fn test_error_display() {
    let err = FailoverError::Auth {
        provider: "openai".to_string(),
        model: "gpt-4".to_string(),
        status: 401,
    };
    let msg = format!("{}", err);
    assert!(msg.contains("openai"));
    assert!(msg.contains("gpt-4"));
    assert!(msg.contains("401"));
}

#[test]
fn test_rate_limit_display() {
    let err = FailoverError::RateLimit {
        provider: "anthropic".to_string(),
        model: "claude-3".to_string(),
        retry_after: Some(60),
    };
    let msg = format!("{}", err);
    assert!(msg.contains("anthropic"));
    assert!(msg.contains("claude-3"));
}

#[test]
fn test_reason_all_variants() {
    assert_eq!(
        FailoverError::Auth {
            provider: "p".to_string(),
            model: "m".to_string(),
            status: 0
        }
        .reason(),
        FailoverReason::Auth
    );
    assert_eq!(
        FailoverError::RateLimit {
            provider: "p".to_string(),
            model: "m".to_string(),
            retry_after: None
        }
        .reason(),
        FailoverReason::RateLimit
    );
    assert_eq!(
        FailoverError::Billing {
            provider: "p".to_string()
        }
        .reason(),
        FailoverReason::Billing
    );
    assert_eq!(
        FailoverError::Timeout {
            provider: "p".to_string(),
            model: "m".to_string(),
        }
        .reason(),
        FailoverReason::Timeout
    );
    assert_eq!(
        FailoverError::Format {
            provider: "p".to_string(),
            message: "m".to_string()
        }
        .reason(),
        FailoverReason::Format
    );
    assert_eq!(
        FailoverError::Overloaded {
            provider: "p".to_string(),
            status: 503,
        }
        .reason(),
        FailoverReason::Overloaded
    );
    assert_eq!(
        FailoverError::Unknown {
            provider: "p".to_string(),
            message: "m".to_string()
        }
        .reason(),
        FailoverReason::Unknown
    );
}

// ---------------------------------------------------------------------------
// Retry-After 填充
// ---------------------------------------------------------------------------

#[test]
fn test_parse_retry_after_seconds() {
    assert_eq!(parse_retry_after(Some("30")), Some(30));
    assert_eq!(parse_retry_after(Some(" 120 ")), Some(120));
    assert_eq!(parse_retry_after(Some("0")), Some(0));
}

#[test]
fn test_parse_retry_after_http_date_future() {
    let target = chrono::Utc::now() + chrono::Duration::hours(1);
    let header = target.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    let got = parse_retry_after(Some(&header)).expect("should parse HTTP-date");
    // ~1h 未来（±5s 换算余量）。
    assert!(got > 3500 && got <= 3600, "got {}s", got);
}

#[test]
fn test_parse_retry_after_http_date_past_is_zero() {
    let target = chrono::Utc::now() - chrono::Duration::hours(1);
    let header = target.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    assert_eq!(parse_retry_after(Some(&header)), Some(0));
}

#[test]
fn test_parse_retry_after_invalid() {
    assert_eq!(parse_retry_after(None), None);
    assert_eq!(parse_retry_after(Some("")), None);
    assert_eq!(parse_retry_after(Some("   ")), None);
    assert_eq!(parse_retry_after(Some("soon")), None);
    assert_eq!(
        parse_retry_after(Some("Wed, 99 Xxx 2026 07:28:00 GMT")),
        None
    );
}

#[test]
fn test_from_status_429_carries_retry_after() {
    let err = FailoverError::from_status("openai", "gpt-4", 429, "slow down", Some(30));
    match err {
        FailoverError::RateLimit { retry_after, .. } => assert_eq!(retry_after, Some(30)),
        other => panic!("expected RateLimit, got {:?}", other),
    }
    // None 形态不受影响。
    let err = FailoverError::from_status("openai", "gpt-4", 429, "slow down", None);
    match err {
        FailoverError::RateLimit { retry_after, .. } => assert_eq!(retry_after, None),
        other => panic!("expected RateLimit, got {:?}", other),
    }
}

#[test]
fn test_retry_after_hint_accessor() {
    let with = FailoverError::RateLimit {
        provider: "p".to_string(),
        model: "m".to_string(),
        retry_after: Some(45),
    };
    assert_eq!(
        with.retry_after_hint(),
        Some(std::time::Duration::from_secs(45))
    );

    let without = FailoverError::RateLimit {
        provider: "p".to_string(),
        model: "m".to_string(),
        retry_after: None,
    };
    assert_eq!(without.retry_after_hint(), None);

    let timeout = FailoverError::Timeout {
        provider: "p".to_string(),
        model: "m".to_string(),
    };
    assert_eq!(timeout.retry_after_hint(), None);
}

#[test]
fn test_retry_after_from_headers_parses() {
    let mut map = reqwest::header::HeaderMap::new();
    assert_eq!(retry_after_from_headers(&map), None);
    map.insert("retry-after", "30".parse().unwrap());
    assert_eq!(retry_after_from_headers(&map), Some(30));
    map.insert("retry-after", "bogus".parse().unwrap());
    assert_eq!(retry_after_from_headers(&map), None);
}

// -- StreamInterrupted --------------------------------------

#[test]
fn stream_interrupted_is_retriable_and_maps_timeout_reason() {
    let e = FailoverError::StreamInterrupted {
        provider: "openai".to_string(),
        model: "gpt-4".to_string(),
        reason: "stream closed without finish_reason".to_string(),
        partial_content: "partial".to_string(),
        has_partial_tool_calls: false,
    };
    assert!(
        e.is_retriable(),
        "流中断与 Timeout 同门（瞬态可重试）——fallback 链必须照常轮转"
    );
    assert_eq!(e.reason(), FailoverReason::Timeout);
    // retry_after_hint 非 RateLimit 恒 None（既有约定不破）。
    assert_eq!(e.retry_after_hint(), None);
}

#[test]
fn stream_interrupted_display_headline_prefix_and_tail_full_partial() {
    // Display 是跨层契约：头行（首个 \n 之前）以 "stream interrupted from
    // provider " 开头 = recovery / llm_error_class 的前缀锚判据；尾段携带
    // partial 全文；chars 计数按字符数非字节数（CJK 诚实）。
    let partial = "第一段\n第二段";
    let e = FailoverError::StreamInterrupted {
        provider: "anthropic".to_string(),
        model: "glm-5".to_string(),
        reason: "connection reset by peer".to_string(),
        partial_content: partial.to_string(),
        has_partial_tool_calls: true,
    };
    let display = e.to_string();
    let headline = display.lines().next().unwrap_or("");
    assert!(
        headline.starts_with("stream interrupted from provider anthropic/glm-5"),
        "头行前缀锚: {headline:?}"
    );
    assert!(
        !headline.contains("第一段"),
        "头行不携带 partial（前缀锚不可被内容伪造的前提）: {headline:?}"
    );
    assert!(
        display.ends_with(partial),
        "尾段携带 partial 全文（多行半截文本完整保留，对抗 A4）: {display:?}"
    );
    assert!(
        headline.contains("已接收 7 字符"),
        "chars 计数按字符数（7 字符非 22 字节）: {headline:?}"
    );
    assert!(
        display.contains("connection reset by peer"),
        "根因链不丢（诚实化纪律）: {display:?}"
    );
    // 契约：分隔符与 tc 标记常量出现在 Display（agent 侧解析器用同
    // 常量解析——字面量与常量漂移在此钉死）。
    assert!(
        display.contains(super::STREAM_PARTIAL_SEPARATOR),
        "partial 分隔符常量必须在 Display（跨 crate 解析契约）: {display:?}"
    );
    assert!(
        headline.contains(super::STREAM_TOOL_CALLS_TRUNCATED_MARK),
        "has_partial_tool_calls=true 头行必须带截断标记（L29 拼接续写判定面）: {headline:?}"
    );
}

#[test]
fn stream_interrupted_display_no_tool_calls_mark_when_false() {
    // 契约另一半：has_partial_tool_calls=false 头行不带标记（可拼接续写）。
    let e = FailoverError::StreamInterrupted {
        provider: "openai".to_string(),
        model: "gpt-5".to_string(),
        reason: "channel closed".to_string(),
        partial_content: "half text".to_string(),
        has_partial_tool_calls: false,
    };
    let display = e.to_string();
    let headline = display.lines().next().unwrap_or("");
    assert!(
        !headline.contains(super::STREAM_TOOL_CALLS_TRUNCATED_MARK),
        "false 不得带标记: {headline:?}"
    );
    assert!(
        display.contains(super::STREAM_PARTIAL_SEPARATOR),
        "分隔符恒在: {display:?}"
    );
}

// -- S16（2026-11-06 三方对比整改）截断路径 usage 记账 ------------------------

#[test]
fn stream_interrupted_estimated_output_tokens_contract() {
    // 非空 partial：下界估计 = ceil(chars/4)，与 Display 头行 chars 计数
    // 同源（同一 partial 字段，两投影不得漂移）。
    let partial = "abcd"; // 4 chars → 1 token
    let e = FailoverError::StreamInterrupted {
        provider: "p".to_string(),
        model: "m".to_string(),
        reason: "conn reset".to_string(),
        partial_content: partial.to_string(),
        has_partial_tool_calls: false,
    };
    assert_eq!(e.estimated_output_tokens(), Some(1), "ceil(4/4)=1");
    // Display 头行的「已接收 N 字符」与估计同字段派生（一致性锚）。
    let display = e.to_string();
    assert!(
        display.contains("已接收 4 字符"),
        "Display chars 计数在场: {display:?}"
    );

    // 5 chars → ceil(5/4)=2（向上取整语义：半 token 也按 1 计，不向下漏）。
    let e = FailoverError::StreamInterrupted {
        provider: "p".to_string(),
        model: "m".to_string(),
        reason: "conn reset".to_string(),
        partial_content: "abcde".to_string(),
        has_partial_tool_calls: false,
    };
    assert_eq!(e.estimated_output_tokens(), Some(2), "ceil(5/4)=2");

    // CJK 按 chars 非字节（7 字符 → 2，与 Display 同口径诚实）。
    let e = FailoverError::StreamInterrupted {
        provider: "p".to_string(),
        model: "m".to_string(),
        reason: "conn reset".to_string(),
        partial_content: "第一段\n第二段".to_string(),
        has_partial_tool_calls: false,
    };
    assert_eq!(e.estimated_output_tokens(), Some(2), "7 chars → ceil=2");
}

#[test]
fn stream_interrupted_estimated_none_on_empty_or_other_variants() {
    // 空 partial → None（服务端缓冲可能有未 flush 产出，报 0 不诚实）。
    let e = FailoverError::StreamInterrupted {
        provider: "p".to_string(),
        model: "m".to_string(),
        reason: "closed before first delta".to_string(),
        partial_content: String::new(),
        has_partial_tool_calls: false,
    };
    assert_eq!(e.estimated_output_tokens(), None, "空 partial 无估计依据");

    // 其余变体恒 None（无 partial 依据；非流断路径没有截断语义）。
    let timeout = FailoverError::Timeout {
        provider: "p".to_string(),
        model: "m".to_string(),
    };
    assert_eq!(timeout.estimated_output_tokens(), None);
    let unknown = FailoverError::Unknown {
        provider: "p".to_string(),
        message: "boom".to_string(),
    };
    assert_eq!(unknown.estimated_output_tokens(), None);
    let auth = FailoverError::Auth {
        provider: "p".to_string(),
        model: "m".to_string(),
        status: 401,
    };
    assert_eq!(auth.estimated_output_tokens(), None);
}

// 回归锁：classify_message_error 与真相源同判——自由文案
// （流内错误事件 / CLI stderr）此前恒 Unknown 不可重试，上游显式瞬态文案
// 放弃 fallback 轮转。
#[test]
fn test_classify_message_error_transient_maps_retriable() {
    // 限流文案 → RateLimit（可轮转）。
    let e = super::classify_message_error("codex", "gpt-4o", " quota exceeded ");
    assert!(
        matches!(e, FailoverError::RateLimit { ref model, retry_after: None, .. }
        if model == "gpt-4o"),
        "quota exceeded 应归 RateLimit: {e:?}"
    );
    assert!(e.is_retriable(), "限流必须可轮转");

    // overloaded 文案按既有约定同归 RateLimit（class_by_message 同判）。
    let e =
        super::classify_message_error("codex", "m", "The model is overloaded, please try again");
    assert!(matches!(e, FailoverError::RateLimit { .. }), "{e:?}");
    assert!(e.is_retriable());

    // 认证文案 → Auth（诚实归因；不可轮转语义正确）。
    let e = super::classify_message_error("codex", "m", "invalid api key");
    assert!(matches!(e, FailoverError::Auth { .. }), "{e:?}");
    assert!(!e.is_retriable());
}

#[test]
fn test_classify_message_error_forbidden_maps_non_retriable() {
    // BUG-20261123-012：403 文案形态（无状态码）→ Forbidden 富化，
    // status 0（Auth 同约定）、message 携带原文案。
    let msg = "This content was flagged per our content policy";
    let e = super::classify_message_error("openai-compat", "m", msg);
    match &e {
        FailoverError::Forbidden {
            provider,
            model,
            status,
            message,
        } => {
            assert_eq!(provider, "openai-compat");
            assert_eq!(model, "m");
            assert_eq!(*status, 0, "纯文案无状态码 → 0（Auth 同约定）");
            assert_eq!(message, msg, "原文案随 message 保留");
        }
        other => panic!("403 文案应归 Forbidden，实际 {other:?}"),
    }
    assert!(!e.is_retriable(), "Forbidden 不可重试");
}

#[test]
fn forbidden_display_reflattens_to_forbidden_via_both_anchors() {
    // 分类诚实性契约（StreamInterrupted 头行前缀锚同门）：Forbidden 的
    // Display 展平文本回灌 classify_llm_error 必须仍判 Forbidden——词锚
    // （"forbidden"）与码锚（"status 403"）双保险，任一单锚缺失该断言红。
    let e = FailoverError::Forbidden {
        provider: "openai".to_string(),
        model: "m".to_string(),
        status: 403,
        message: "policy strike".to_string(),
    };
    let flat = e.to_string();
    assert!(flat.contains("forbidden"), "词锚在场：{flat}");
    assert!(flat.contains("status 403"), "码锚在场：{flat}");
    assert_eq!(
        nemesis_utils::llm_error_class::classify_llm_error(&flat),
        Some(nemesis_utils::llm_error_class::LlmErrorClass::Forbidden),
        "Display 展平回灌必须仍判 Forbidden: {flat}"
    );
}

#[test]
fn test_classify_message_error_unclassifiable_falls_back_unknown() {
    // 黑名单架构（2026-11-24 C1）：未收录文案 → "stream failure (model X):"
    // 前缀化 Unknown **可重试**（codex 官方 parse_failed_response 同语义
    // ——未识别默认可重试；白名单「未识别=不可重试」永远有词表漏网）。
    let msg = "totally novel failure mode";
    let e = super::classify_message_error("codex-cli", "m", msg);
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(
                message, "stream failure (model m): totally novel failure mode",
                "未收录文案必须带流内失败前缀: {message:?}"
            );
        }
        other => panic!("未收录文案应落前缀化 Unknown，实际 {other:?}"),
    }
    assert!(e.is_retriable(), "黑名单翻转：未识别默认可重试");

    // 真实事故串形态（一词之差漏网实证）：现网
    // "Upstream response stream was interrupted" 同样落前缀化可重试。
    let e = super::classify_message_error(
        "codex",
        "gpt-5.6-sol",
        "Upstream response stream was interrupted",
    );
    assert!(e.is_retriable(), "事故串必须可自愈: {e:?}");

    // Format 类文案 = 已识别终态，维持无前缀不可重试（不翻转）。
    let e = super::classify_message_error("claude-cli", "m", "invalid request format: x");
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(message, "invalid request format: x", "终态不前缀");
        }
        other => panic!("Format 文案应维持无前缀 Unknown，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
}

// （2026-11-06） 回归锁：上下文溢出归 Unknown 携带原文（不新增
// FailoverError 变体——换 provider 大概率同溢，不轮转语义正确；loop 层
// 靠分类结果/文案族路由进响应式压缩，不靠 Failover 变体）。
#[test]
fn test_classify_message_error_context_overflow_maps_unknown_with_original() {
    // 文案路径：anthropic lane 经典形态。
    let msg = "prompt is too long: 250000 tokens > 200000 maximum";
    let e = super::classify_message_error("anthropic", "claude-x", msg);
    match &e {
        FailoverError::Unknown { provider, message } => {
            assert_eq!(provider, "anthropic");
            assert_eq!(message, msg, "原文案必须随 message 保留");
        }
        other => panic!("溢出文案应归 Unknown 携带原文，实际 {other:?}"),
    }
    assert!(!e.is_retriable(), "溢出不可重试（换 provider 大概率同溢）");

    // 状态码路径：400 + overflow body——from_status 包成 "status 400: <body>"
    // 形态 Unknown，body 在 message 里，B29 文案族对 message 匹配照常命中。
    let e = super::FailoverError::from_status(
        "openai-compat",
        "glm-x",
        400,
        "this model's maximum context length is 8192 tokens, however you requested 12000",
        None,
    );
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert!(message.starts_with("status 400: "), "{message:?}");
            assert!(
                super::super::error_classifier::classify_reason(message)
                    == Some(crate::failover::FailoverReason::Format),
                "溢出 body 走状态码包装后仍应可归因（Format 同门）: {message:?}"
            );
        }
        other => panic!("400+overflow body 应维持 status 400 形态 Unknown，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
}

// ==========================================================================
// classify_stream_error_payload 统一分类入口（2026-11-17 治本批）
// ------------------------------------------------------------------
// 三 lane 流内错误事件采集点此前各自手搓（openai 兼容 lane 只抽 message
// 丢 code——cc-switch 429 风暴根因：状态码在采集点丢弃，文案不在两级
// 词表 → Unknown 不可重试，429 信号永不进限流退避环）。本矩阵钉死探测
// 序：码（code/status/status_code）→ anthropic type 枚举 → 文案 → fallback。
// ==========================================================================

#[test]
fn stream_error_payload_numeric_code_maps_via_from_status() {
    // cc-switch 实测形态（带码变体）：code=429 数字在场，message 无词表词
    // ——命中唯一解释是码采集，不是文本兜底（证据链隔离）。
    let payload: serde_json::Value = serde_json::from_str(
        r#"{"error":{"code":429,"message":"SERR_CODE_429_MARK upstream busy, try later"}}"#,
    )
    .unwrap();
    let err = classify_stream_error_payload(&payload, "http-compat", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "code=429 必须经 from_status 归 RateLimit: {err:?}"
    );
    assert!(err.is_retriable(), "限流必须可轮转: {err:?}");
}

#[test]
fn stream_error_payload_string_code_and_key_aliases() {
    // "429" 纯数字字符串形态 + 三键位别名（不同网关命名习惯）。
    for key in ["code", "status", "status_code"] {
        let payload = serde_json::json!({ "error": { key: "429", "message": "busy" } });
        let err = classify_stream_error_payload(&payload, "p", "m", "fb".into());
        assert!(
            matches!(err, FailoverError::RateLimit { .. }),
            "key={key} 纯数字字符串码应命中: {err:?}"
        );
    }
}

#[test]
fn stream_error_payload_zero_code_falls_through_to_message() {
    // code=0（缺省哨兵）跳过 → 文案探测兜底。
    let payload =
        serde_json::json!({"error": {"code": 0, "message": "quota exceeded for project"}});
    let err = classify_stream_error_payload(&payload, "p", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "code=0 跳过，文案 quota exceeded 兜底: {err:?}"
    );
}

#[test]
fn stream_error_payload_unmapped_code_defers_to_message() {
    // 未收录码（418）不产 Unknown 掩埋 message 真语义——让位文案探测。
    let payload = serde_json::json!({"error": {"code": 418, "message": "teapot quota exceeded"}});
    let err = classify_stream_error_payload(&payload, "p", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "未收录码让位文案探测: {err:?}"
    );
}

#[test]
fn stream_error_payload_numeric_code_carries_message_for_terminal_classes() {
    // BUG-20261204-011：数字码臂此前恒传空 body——403/400 类的 err_obj
    // message 在场也被丢成空白（Forbidden 用户终局文案失去真实拒绝原因；
    // 与 ② 字符串码臂「err_obj message 随 Forbidden 携带」的既有契约
    // 不一致）。数字码 + message 在场必须同 ② 臂保留文案。
    let payload = serde_json::json!({"error": {
        "code": 403,
        "message": "This content was flagged per our content policy"
    }});
    let err = classify_stream_error_payload(&payload, "p", "m", "fb".into());
    match &err {
        FailoverError::Forbidden {
            status, message, ..
        } => {
            assert_eq!(*status, 403, "数字码状态真值保留");
            assert_eq!(
                message, "This content was flagged per our content policy",
                "err_obj message 必须随 Forbidden 携带（与 ② 臂同契约）"
            );
        }
        other => panic!("code=403 应归 Forbidden，实际 {other:?}"),
    }
    assert!(!err.is_retriable(), "Forbidden 终态不可重试");

    // 400 数字码 → Format 归宿 Unknown，"status N: " 前缀 + 文案摘要
    //（loop 侧 is_context_error 词表消费面形态不丢）。
    let payload = serde_json::json!({"error": {"code": 400, "message": "missing required param"}});
    let err = classify_stream_error_payload(&payload, "openai", "gpt-x", "fb".into());
    match &err {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(
                message, "status 400: missing required param",
                "400 数字码臂文案随 from_status 既有前缀形态携带"
            );
        }
        other => panic!("code=400 应归 Unknown(status 前缀形态)，实际 {other:?}"),
    }
    assert!(!err.is_retriable(), "Format 终态不可重试");

    // 可重试类（RateLimit）零影响：无 message 槽位，行为不变。
    let payload = serde_json::json!({"error": {"code": 429, "message": "busy"}});
    let err = classify_stream_error_payload(&payload, "p", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "429 数字码臂归 RateLimit 不受影响: {err:?}"
    );
}

#[test]
fn stream_error_payload_nocode_concurrency_wording_maps_rate_limit() {
    // cc-switch 实测形态（无码变体）：无 code 键，文案兜底
    //（matches_rate_limit "concurrency limit" 词，llm_error_class 同批加入）。
    let payload =
        serde_json::json!({"error": {"message": "Concurrency limit exceeded for account"}});
    let err = classify_stream_error_payload(&payload, "http-compat", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "无码文案 concurrency limit 应归 RateLimit: {err:?}"
    );
}

#[test]
fn stream_error_payload_anthropic_type_enumeration() {
    // anthropic 官方 type 全集（原 lane 私有表并入单点），信封形态
    // {"type":"error","error":{...}}。
    let envelope =
        |t: &str| serde_json::json!({"type": "error", "error": {"type": t, "message": "boom"}});
    for t in ["overloaded_error", "api_error"] {
        let err = classify_stream_error_payload(&envelope(t), "anthropic", "m", "fb".into());
        match err {
            FailoverError::Overloaded { status, .. } => {
                assert_eq!(status, 0, "SSE error 事件无状态码 → 0（{t}）");
            }
            other => panic!("{t} 应归 Overloaded{{status:0}}，实际 {other:?}"),
        }
    }
    let err =
        classify_stream_error_payload(&envelope("rate_limit_error"), "anthropic", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "rate_limit_error: {err:?}"
    );
    // authentication 与 permission 分家（BUG-20261123-012）：Auth 与
    // Forbidden 各归各桶，均 status 0（SSE error 事件无 HTTP 状态码）。
    let err = classify_stream_error_payload(
        &envelope("authentication_error"),
        "anthropic",
        "m",
        "fb".into(),
    );
    match err {
        FailoverError::Auth { status, .. } => {
            assert_eq!(status, 0, "SSE error 事件无状态码 → 0");
        }
        other => panic!("authentication_error 应归 Auth{{status:0}}，实际 {other:?}"),
    }
    let err =
        classify_stream_error_payload(&envelope("permission_error"), "anthropic", "m", "fb".into());
    match &err {
        FailoverError::Forbidden {
            status, message, ..
        } => {
            assert_eq!(*status, 0, "SSE error 事件无状态码 → 0");
            assert_eq!(message, "boom", "err_obj message 随 Forbidden 携带");
        }
        other => panic!("permission_error 应归 Forbidden{{status:0}}，实际 {other:?}"),
    }
    assert!(!err.is_retriable());
    let err =
        classify_stream_error_payload(&envelope("billing_error"), "anthropic", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::Billing { .. }),
        "billing_error: {err:?}"
    );
    let err =
        classify_stream_error_payload(&envelope("timeout_error"), "anthropic", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::Timeout { .. }),
        "timeout_error: {err:?}"
    );
}

#[test]
fn stream_error_payload_error_as_string_form() {
    // `error` 本身是字符串的形态（部分网关）：文案兜底收录。
    let payload = serde_json::json!({"error": "resource has been exhausted"});
    let err = classify_stream_error_payload(&payload, "p", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "error 字符串形态应走文案兜底: {err:?}"
    );
}

#[test]
fn stream_error_payload_bare_event_whole_payload_probe() {
    // codex 裸 `error` 事件形态：无 /error 子对象 → 整个 payload 探测。
    let payload = serde_json::json!({"type": "error", "code": 429, "message": "slow down"});
    let err = classify_stream_error_payload(&payload, "codex", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "裸事件整载荷码探测: {err:?}"
    );
}

#[test]
fn stream_error_payload_unrecognized_falls_back_to_unknown() {
    // 黑名单架构（2026-11-24 C1）：全无（无码/无收录 type/无 message）→
    // 前缀化 Unknown **可重试**，调用方现场描述随前缀保留。
    let payload = serde_json::json!({"error": {"whatever": 1}});
    let err = classify_stream_error_payload(&payload, "p", "m", "fb fallback".into());
    match &err {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(
                message, "stream failure (model m): fb fallback",
                "④ 必须带流内失败前缀: {message:?}"
            );
        }
        other => panic!("全无探测命中应落前缀化 Unknown 兜底，实际 {other:?}"),
    }
    assert!(err.is_retriable(), "黑名单翻转：未识别默认可重试");
}

// ==========================================================================
// 黑名单架构语料库（2026-11-24 C1/C2/C3）
// ------------------------------------------------------------------
// 现网事故："Upstream response stream was interrupted"（codex 中转礼貌
// 报错的应用层事件形态）——与 loop 瞬态词表 "stream interrupted" 一词
// 之差漏网，Unknown 不可重试直接终局中断会话。本组钉死三面同判与终态
// 保护。
// ==========================================================================

#[test]
fn stream_failure_incident_string_end_to_end() {
    // 真实事故串流内事件形态：C2 措辞族收录后 ③ 文案兜底直接归
    // Timeout 变体（比前缀化 Unknown 更进一步——连 Unknown 都不落，
    // 轮转/退避/观测三面同 HTTP 超时同判）。
    let payload =
        serde_json::json!({"error": {"message": "Upstream response stream was interrupted"}});
    let err = classify_stream_error_payload(&payload, "codex", "gpt-5.6-sol", "fb".into());
    match &err {
        FailoverError::Timeout { provider, model } => {
            assert_eq!(provider, "codex");
            assert_eq!(model, "gpt-5.6-sol");
        }
        other => panic!("事故串应归 Timeout 变体，实际 {other:?}"),
    }
    assert!(err.is_retriable(), "事故串必须可自愈");
    // Display 展平回灌 loop 侧分类器（string 通路）必须同判 Timeout。
    assert_eq!(
        nemesis_utils::llm_error_class::classify_llm_error(&err.to_string()),
        Some(nemesis_utils::llm_error_class::LlmErrorClass::Timeout),
        "Display 展平回灌必须仍判 Timeout: {}",
        err
    );
}

#[test]
fn stream_failure_novel_wording_prefixed_unknown_retriable_via_display() {
    // 全新未收录文案（词表永远可能漏网的形态）→ 前缀化 Unknown 可重试；
    // Display 展平回灌 classify_llm_error 必须 hit C1 入口短路归 Timeout
    // （三面同判：is_retriable / 入口短路 / loop 瞬态词表）。
    let e = super::classify_message_error("codex", "m", "brand new upstream hiccup XYZ-42");
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(
                message,
                "stream failure (model m): brand new upstream hiccup XYZ-42"
            );
        }
        other => panic!("未收录文案应落前缀化 Unknown，实际 {other:?}"),
    }
    assert!(e.is_retriable());
    assert_eq!(
        nemesis_utils::llm_error_class::classify_llm_error(&e.to_string()),
        Some(nemesis_utils::llm_error_class::LlmErrorClass::Timeout),
        "前缀化 Unknown Display 展平必须 hit 入口短路: {}",
        e
    );
    // ④ 全无形态同判（fallback 文本随前缀保留）。
    let payload = serde_json::json!({"error": {"details": {"code": "XX"}}});
    let err = classify_stream_error_payload(&payload, "p", "m", "upstream SSE failed event".into());
    assert!(err.is_retriable(), "④ 全无必须可重试: {err:?}");
    assert_eq!(
        nemesis_utils::llm_error_class::classify_llm_error(&err.to_string()),
        Some(nemesis_utils::llm_error_class::LlmErrorClass::Timeout),
    );
}

#[test]
fn stream_failure_terminal_classes_stay_terminal() {
    // 终态保护：已识别终态类一律不前缀、不可重试（黑名单只翻转未识别）。
    // Auth 文案：CLI lane / 流内 ③ 同判。
    let e = super::classify_message_error("codex-cli", "m", "invalid api key provided");
    assert!(matches!(e, FailoverError::Auth { .. }), "{e:?}");
    assert!(!e.is_retriable());
    // 流内 ② anthropic type：authentication_error → Auth{status:0} 不变
    // （Auth Display 不携带 message，原文案只进日志不进错误值——② 命中
    // 即 return，④ 兜底收不到）。
    let payload =
        serde_json::json!({"error": {"type": "authentication_error", "message": "bad key"}});
    let err = classify_stream_error_payload(&payload, "anthropic", "m", "fb".into());
    assert!(
        matches!(err, FailoverError::Auth { status: 0, .. }),
        "② 终态映射不前缀不翻面: {err:?}"
    );
    assert!(!err.is_retriable());
    // ContextOverflow：Unknown 原样（原文案保留，loop 靠分类结果路由
    // 响应式压缩——前缀会破坏 classify_llm_error 对原文案的命中）。
    let e = super::classify_message_error(
        "anthropic",
        "m",
        "prompt is too long: 250000 tokens > 200000 maximum",
    );
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert!(
                !message.starts_with("stream failure"),
                "溢出终态不得带流内失败前缀: {message:?}"
            );
            assert!(message.contains("prompt is too long"), "原文案保留");
        }
        other => panic!("溢出应维持无前缀 Unknown，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
}

#[test]
fn stream_failure_prefix_short_circuit_beats_excerpt_pollution() {
    // 污染防御：④ fallback excerpt 携带上游 JSON 字段（可能含 auth/
    // 限流措辞或数字），C1 入口短路必须先于一切词表——前缀内文本
    // 不参与分类（黑名单语义：未识别默认可重试，单一归宿 Timeout）。
    for excerpt in [
        "upstream SSE failed event: {\"details\":{\"reason\":\"expired token\"}}",
        "upstream SSE failed event: {\"remaining\":429,\"plan\":\"free\"}",
        "upstream SSE failed event: {\"status_code\":401}",
    ] {
        let e = FailoverError::Unknown {
            provider: "codex".to_string(),
            message: format!("stream failure (model m): {excerpt}"),
        };
        assert_eq!(
            nemesis_utils::llm_error_class::classify_llm_error(&e.to_string()),
            Some(nemesis_utils::llm_error_class::LlmErrorClass::Timeout),
            "excerpt 污染不得改判: {}",
            e
        );
    }
    // 对照：无前缀的同类 excerpt 文本照常被词表捕获（Auth/RateLimit）——
    // 短路只锚自产前缀，不吞其他错误的正常分类。
    assert_eq!(
        nemesis_utils::llm_error_class::classify_llm_error(
            "unknown error from provider codex: {\"reason\":\"expired token\"}"
        ),
        Some(nemesis_utils::llm_error_class::LlmErrorClass::Auth),
    );
}

// ==========================================================================
// 错误码处理一次性补全（2026-11-24）：class_by_code 流内 ①b / HTTP
// classify_http_error_body 码感知。三方调查合并语义（codex 终态黑名单 /
// openclaw 429 先查 billing / openai 官方 type）。
// ==========================================================================

/// 流内 ②：字符串语义码 / type 探测（原 anthropic 私有枚举并入码表）。
#[test]
fn stream_payload_string_code_probe() {
    // message 缺失只剩码——旧路径落 ④ 前缀化可重试（终态错误进瞬态桶
    // 烧预算），现码直判 Billing 终态：
    let payload = serde_json::json!({"error": {"code": "insufficient_quota"}});
    let e = classify_stream_error_payload(&payload, "openai", "gpt-x", "fb".into());
    match &e {
        FailoverError::Billing { .. } => {}
        other => panic!("insufficient_quota 码应归 Billing，实际 {other:?}"),
    }
    assert!(!e.is_retriable(), "配额耗尽终态不可重试");

    // openai 家族 type（openclaw FAILOVER_ERROR_TYPE_REASONS 同判）：
    let payload = serde_json::json!({"error": {
        "type": "invalid_request_error", "message": "missing required param"
    }});
    let e = classify_stream_error_payload(&payload, "openai", "gpt-x", "fb".into());
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(
                message, "missing required param",
                "Format 归宿 Unknown 携原文案"
            );
        }
        other => panic!("invalid_request_error 应归 Unknown 终态，实际 {other:?}"),
    }
    assert!(
        !e.is_retriable(),
        "请求格式终态不可重试（旧路径词表 miss 落 ④ 可重试）"
    );

    // openai server_error → Overloaded 可重试（流内无状态码 → status 0）：
    let payload = serde_json::json!({"error": {"type": "server_error", "message": "boom"}});
    let e = classify_stream_error_payload(&payload, "openai", "gpt-x", "fb".into());
    match e {
        FailoverError::Overloaded { status, .. } => {
            assert_eq!(status, 0, "SSE error 事件无 HTTP 状态码 → 0");
        }
        other => panic!("server_error 应归 Overloaded{{status:0}}，实际 {other:?}"),
    }

    // codex 流内码（parse_failed_response 同族）：
    let payload =
        serde_json::json!({"error": {"code": "rate_limit_exceeded", "message": "slow down"}});
    let e = classify_stream_error_payload(&payload, "codex", "m", "fb".into());
    assert!(matches!(e, FailoverError::RateLimit { .. }), "{e:?}");

    // ContextOverflow 码 → Unknown 终态 + 分类器回灌压缩环路由：
    let payload = serde_json::json!({"error": {"code": "context_length_exceeded"}});
    let e = classify_stream_error_payload(&payload, "openai", "m", "fb".into());
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(
                nemesis_utils::llm_error_class::classify_llm_error(message),
                Some(nemesis_utils::llm_error_class::LlmErrorClass::ContextOverflow),
                "码形态 message 应命中 B29 文案族 → loop 压缩环: {message:?}"
            );
        }
        other => panic!("context_length_exceeded 应归 Unknown，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
}

/// 码先于文案：`insufficient_quota` 的 openai 官方文案被限流词表
/// "exceeded your current quota" 覆盖——码探测在前，不得被吸进 RateLimit。
#[test]
fn stream_payload_code_beats_rate_limit_wording() {
    let payload = serde_json::json!({"error": {
        "code": "insufficient_quota",
        "type": "insufficient_quota",
        "message": "You exceeded your current quota, please check your plan and billing details."
    }});
    let e = classify_stream_error_payload(&payload, "openai", "gpt-x", "fb".into());
    match e {
        FailoverError::Billing { .. } => {}
        other => panic!("码语义必须先于文案词表（Billing 非 RateLimit），实际 {other:?}"),
    }
}

/// HTTP 码感知：核心事故场景——OpenAI quota 错误 = HTTP 429 +
/// `error.type="insufficient_quota"`（官方语义=配额耗尽重试无意义）。
/// 旧路径 429 臂归 RateLimit 可重试，终态错误在状态码掩护下无限重试。
#[test]
fn http_body_429_with_insufficient_quota_maps_billing_terminal() {
    let body = r#"{"error": {"message": "You exceeded your current quota, please check your plan and billing details.", "type": "insufficient_quota", "code": "insufficient_quota"}}"#;
    let e = FailoverError::classify_http_error_body("openai", "gpt-x", 429, body, None);
    match e {
        FailoverError::Billing { .. } => {}
        other => panic!("429+insufficient_quota 应归 Billing 终态，实际 {other:?}"),
    }
}

/// HTTP 码感知：400 + context_length_exceeded → Unknown "status 400: "
/// 形态（loop is_context_error 词表消费面）+ 分类器 ContextOverflow。
#[test]
fn http_body_400_context_length_maps_overflow_with_status_prefix() {
    let body = r#"{"error": {"code": "context_length_exceeded", "message": "maximum context length is 8192 tokens"}}"#;
    let e = FailoverError::classify_http_error_body("openai", "m", 400, body, None);
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert!(message.starts_with("status 400: "), "{message:?}");
            assert_eq!(
                nemesis_utils::llm_error_class::classify_llm_error(message),
                Some(nemesis_utils::llm_error_class::LlmErrorClass::ContextOverflow),
            );
        }
        other => panic!("400+context_length_exceeded 应归 Unknown 带 status 前缀，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
}

/// HTTP 码感知：403 + insufficient_balance（DeepSeek 实测形态）→
/// Billing（终态归因修正——旧路径归 Forbidden，处置同门但归因失真）。
#[test]
fn http_body_403_insufficient_balance_maps_billing() {
    let body = r#"{"error": {"code": "insufficient_balance", "message": "Insufficient Balance"}}"#;
    let e = FailoverError::classify_http_error_body("deepseek", "m", 403, body, None);
    match e {
        FailoverError::Billing { .. } => {}
        other => panic!("403+insufficient_balance 应归 Billing，实际 {other:?}"),
    }
}

/// HTTP 码感知零回退：无码 body 走 from_status 现状；非 JSON body 同。
#[test]
fn http_body_without_code_falls_back_from_status() {
    // 无字符串码（message 文案形态）→ from_status：429 → RateLimit 可重试。
    let body = r#"{"error": {"message": "too many requests, slow down"}}"#;
    let e = FailoverError::classify_http_error_body("openai", "m", 429, body, Some(30));
    match e {
        FailoverError::RateLimit { retry_after, .. } => {
            assert_eq!(retry_after, Some(30), "retry_after 头语义保持");
        }
        other => panic!("429 无码应维持 RateLimit，实际 {other:?}"),
    }
    // 非 JSON body → from_status 现状（Overloaded 臂）。
    let e = FailoverError::classify_http_error_body(
        "openai",
        "m",
        502,
        "<html>bad gateway</html>",
        None,
    );
    match &e {
        FailoverError::Overloaded { status, .. } => assert_eq!(*status, 502),
        other => panic!("502 非 JSON body 应维持 Overloaded，实际 {other:?}"),
    }
    // 418 未收录状态码 + 未收录码 → from_status None 臂 Unknown。
    let e = FailoverError::classify_http_error_body("openai", "m", 418, "i am a teapot", None);
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert!(message.starts_with("status 418: "), "{message:?}");
        }
        other => panic!("418 应维持 Unknown，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
}

/// 保守单向闸：码给出的瞬态不推翻状态码的异类终态默认——
/// 401 + "rate_limit_exceeded" 荒谬载荷保 Auth（终态判定不被可疑
/// 载荷翻转）；状态码未收录时码瞬态照常采用。
#[test]
fn http_body_transient_code_never_overrides_terminal_status() {
    let body = r#"{"error": {"code": "rate_limit_exceeded", "message": "throttled"}}"#;
    // 401 Auth 终态默认不被瞬态码推翻：
    let e = FailoverError::classify_http_error_body("openai", "m", 401, body, None);
    assert!(matches!(e, FailoverError::Auth { .. }), "{e:?}");
    // 400 Format 终态默认不被瞬态码推翻（400+rate_limit 码形态优先保
    // Format——400 本身就是请求被拒，码疑似错标）：
    let e = FailoverError::classify_http_error_body("openai", "m", 400, body, None);
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert!(message.starts_with("status 400: "), "{message:?}");
        }
        other => panic!("400+瞬态码应维持 Format 归宿 Unknown，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
    // 418 未收录 → 码瞬态采用（状态码默认缺席，码是唯一信号）：
    let e = FailoverError::classify_http_error_body("openai", "m", 418, body, None);
    assert!(matches!(e, FailoverError::RateLimit { .. }), "{e:?}");
    // 429 同类（RateLimit==RateLimit）→ 码采用无行为差（retry_after 传递）：
    let e = FailoverError::classify_http_error_body("openai", "m", 429, body, Some(7));
    match e {
        FailoverError::RateLimit { retry_after, .. } => assert_eq!(retry_after, Some(7)),
        other => panic!("{other:?}"),
    }
}

/// HTTP 码感知：404 + model_not_found → Unknown 终态（Format 归宿，
/// codex/openclaw 处置同门——不轮转同模型）。
#[test]
fn http_body_404_model_not_found_maps_terminal_unknown() {
    let body = r#"{"error": {"code": "model_not_found", "message": "The model 'gpt-obsolete' does not exist"}}"#;
    let e = FailoverError::classify_http_error_body("openai", "gpt-obsolete", 404, body, None);
    match &e {
        FailoverError::Unknown { message, .. } => {
            assert!(message.contains("does not exist"), "{message:?}");
        }
        other => panic!("404+model_not_found 应归 Unknown 终态，实际 {other:?}"),
    }
    assert!(!e.is_retriable());
}

#[tokio::test]
async fn transport_error_connect_phase_timeout_gets_marker() {
    // BUG-20261231-004：连接阶段超时（is_timeout + is_connect）必须落
    // "connect error" 盖章通道并携带稳定标记 "connect timeout"——修复前
    // 伪装 Timeout（Display 无不可达标记），B66 网络等待环形态表永远匹配
    // 不上，黑洞场景落 transient 快速环终局裸报错。
    // 环境依赖：TEST-NET-3（203.0.113.1）需被上游黑洞（常规默认）；
    // 若环境对它即时拒绝（ICMP unreachable 瞬回，is_timeout 不成立走普通
    // connect error 路径），诚实跳过不造假红。
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_millis(500))
        .build()
        .expect("client");
    let err = client
        .get("http://203.0.113.1:9/")
        .send()
        .await
        .expect_err("TEST-NET-3 黑洞应请求失败");
    assert!(err.is_connect(), "探针错误必须是连接阶段失败: {err}");
    if !err.is_timeout() {
        eprintln!(
            "SKIP: 环境对 203.0.113.1 即时拒绝而非黑洞（is_timeout=false），\
             连接阶段超时臂无法在本环境构造"
        );
        return;
    }
    let mapped = transport_error("http-compat", "testnet", &err);
    match &mapped {
        FailoverError::Unknown { message, .. } => {
            assert!(
                message.starts_with("connect error (model testnet): connect timeout:"),
                "连接阶段超时必须带 connect timeout 稳定标记: {message}"
            );
            assert!(
                mapped.is_retriable(),
                "connect error 前缀必须可重试（fallback 轮转）"
            );
            assert_eq!(mapped.reason(), FailoverReason::Unknown);
        }
        other => panic!("连接阶段超时不得伪装 Timeout: {other:?}"),
    }
}
