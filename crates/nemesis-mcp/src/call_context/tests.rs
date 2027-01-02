//! call_context 单测：作用域内可取、作用域外回缺省、嵌套内层优先、
//! 不跨 spawn（文档化边界）。

use super::*;

fn sample(tag: &str) -> CallContext {
    CallContext {
        session_key: Some(format!("session:{tag}")),
        chat_id: Some(format!("chat:{tag}")),
    }
}

#[tokio::test]
async fn scoped_context_visible_inside_and_default_outside() {
    assert_eq!(current_call_context(), CallContext::default());
    let ctx = sample("a");
    let seen = with_call_context(ctx.clone(), async {
        tokio::task::yield_now().await;
        current_call_context()
    })
    .await;
    assert_eq!(seen, ctx);
    assert_eq!(current_call_context(), CallContext::default());
}

#[tokio::test]
async fn nested_scope_inner_wins_then_outer_restored() {
    let outer = sample("outer");
    let inner = sample("inner");
    with_call_context(outer.clone(), async {
        assert_eq!(current_call_context(), outer);
        with_call_context(inner.clone(), async {
            assert_eq!(current_call_context(), inner);
        })
        .await;
        assert_eq!(current_call_context(), outer);
    })
    .await;
}

#[tokio::test]
async fn not_inherited_by_spawned_task() {
    // task-local 不跨 spawn：包裹必须落在被等待 future 的内侧。
    let ctx = sample("spawned");
    let inside = with_call_context(ctx, async {
        tokio::spawn(async { current_call_context() })
            .await
            .unwrap()
    })
    .await;
    assert_eq!(inside, CallContext::default());
}
