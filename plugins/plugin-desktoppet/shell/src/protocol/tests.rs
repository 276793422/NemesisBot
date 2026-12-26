//! 应答分类与状态解析测试（B3：行协议客户端退役，TCP 面测试随之退役；
//! 桥层故障注入面见 testutil 与 runtime/tools 的注入替身测试）。

use serde_json::json;

use super::*;

#[test]
fn from_frame_classifies_ok_err_and_timeout() {
    // ok:true = Ok
    let Reply::Ok(reply) = Reply::from_frame(json!({"ok":true,"state":{"pid":1}})) else {
        panic!("ok:true 应为 Ok");
    };
    assert_eq!(reply["state"]["pid"], json!(1));

    // ok:false（桌宠处理了并拒绝）= Err
    match Reply::from_frame(json!({"ok":false,"err":"no such action"})) {
        Reply::Err(reply) => assert_eq!(reply["err"], json!("no such action")),
        other => panic!("拒绝应答应为 Err，实际 {other:?}"),
    }

    // 桌宠侧超时帧 = Timeout（指令已送达，等它恢复后生效）。分类只看错误码
    // `timeout`——上面的普通拒绝帧归 Err 即反例
    assert!(
        matches!(
            Reply::from_frame(json!({"ok":false,"err":PET_ERR_TIMEOUT})),
            Reply::Timeout
        ),
        "挂起帧应为 Timeout"
    );

    // 形态对不上的已解析帧（不是对象 / 缺 ok 键）归 Err（载荷=原始帧），
    // 不是不可达。非 JSON 文本到不了这一层——桥在取回应答时就按不可达
    // 处理了（host_bridge 测试钉住）
    for odd in [json!("not-an-object"), json!(""), json!({}), json!(null)] {
        match Reply::from_frame(odd.clone()) {
            Reply::Err(v) => assert_eq!(v, odd),
            other => panic!("形态对不上的帧 {odd} 应为 Err，实际 {other:?}"),
        }
    }
}

#[test]
fn state_reply_shape_is_validated() {
    let full = json!({"ok":true,"state":{"pid":7,"managed":false,"version":"1.2.3"}});
    assert_eq!(
        parse_state(&full),
        Some(PetInfo {
            pid: 7,
            managed: false,
            version: "1.2.3".into()
        })
    );
    for bad in [
        json!({"ok":true}),
        json!({"ok":true,"state":{}}),
        json!({"ok":true,"state":{"pid":0}}),
        json!({"ok":true,"state":{"pid":"7"}}),
        json!({"ok":true,"state":{"pid":u64::MAX}}),
        json!({"ok":true,"state":{"pid":-1}}),
    ] {
        assert_eq!(parse_state(&bad), None, "{bad}");
    }
    // managed / version 缺席给保守默认
    assert_eq!(
        parse_state(&json!({"ok":true,"state":{"pid":9}})),
        Some(PetInfo {
            pid: 9,
            managed: false,
            version: String::new()
        })
    );
}
