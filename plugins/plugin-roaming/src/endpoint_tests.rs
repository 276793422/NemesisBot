//! endpoint 投影单测（复查二轮②）：`NetObservation` serialize wire 形态
//! 钉死——`qad_v4` rename 是插件↔宿主两侧键名契约的插件侧锚。宿主桥侧
//! deserialize 对未知键**静默**兜 default false（无 loud 防御），键名漂移
//! 的防线 = 本测试（插件 wire 形态）+ 宿主侧 net_projection 三态测试
//! （plugin_bridge/tests.rs）——任一侧漂移即对应测试红。

use crate::endpoint::NetObservation;

/// wire 形态逐键钉死：`{"qad_v4": bool, "observed_v4": str|null}`——字段
/// 改名/rename 丢失即本测试红（否则宿主静默读 false，QAD 死活不可观测）。
#[test]
fn net_observation_serialize_wire_key_is_qad_v4() {
    let hit = NetObservation {
        udp_v4: true,
        observed_v4: Some("36.110.60.241:34287".to_string()),
    };
    assert_eq!(
        serde_json::to_value(&hit).expect("serialize"),
        serde_json::json!({"qad_v4": true, "observed_v4": "36.110.60.241:34287"}),
        "wire 键名 = qad_v4（rename 契约——插件侧形态与宿主投影同构）"
    );
    let miss = NetObservation {
        udp_v4: false,
        observed_v4: None,
    };
    assert_eq!(
        serde_json::to_value(&miss).expect("serialize"),
        serde_json::json!({"qad_v4": false, "observed_v4": null}),
        "未到账形态：observed_v4 = null（非缺键——宿主 Option 语义依赖显式 null/有值）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261221-027 回归锁：read_up_to 循环读满语义（QUIC read() 短读纪律）
// ---------------------------------------------------------------------------

/// 裸 iroh 端点对（Minimal 预设：无中继无发现层，`addr()` 自带直连地址互拨
/// ——`iroh:<hex>@<ip:port>` 形态的服务器侧等价物）。客户端把 ROAMING_PING
/// 分两段写、段间睡眠 400ms：服务端首读时只有前 4 字节可读（短读），
/// read_up_to 必须循环补满——断言实读 n == 7 且字节吻合。修复前 ping_addr
/// 的单次 read 形态在本场景必得 4 字节假失败（「回声不符」误报探针挂）；
/// read_up_to 是 ping 探针（修复后）与 accept 面 PING 判别共用的单一读
/// 纪律源，本测试钉住循环语义本身。
#[tokio::test]
async fn read_up_to_loops_across_split_delivery() {
    use iroh::endpoint::presets;
    use iroh::{Endpoint, SecretKey};
    use std::time::Duration;

    let alpn = crate::endpoint::ROAMING_ALPN.as_bytes().to_vec();

    // 服务端：Minimal 预设 + accept 侧 ALPN 预注册（spawn_endpoint 同注：
    // dial 侧无需注册）。
    let sk_s = SecretKey::from_bytes(&crate::identity::Identity::generate().seed());
    let ep_s = Endpoint::builder(presets::Minimal)
        .secret_key(sk_s)
        .alpns(vec![alpn])
        .bind()
        .await
        .expect("服务端 endpoint bind");
    // 客户端：dial 侧，无 ALPN 注册。
    let sk_c = SecretKey::from_bytes(&crate::identity::Identity::generate().seed());
    let ep_c = Endpoint::builder(presets::Minimal)
        .secret_key(sk_c)
        .bind()
        .await
        .expect("客户端 endpoint bind");

    // 服务端任务：accept 一条入站连接 → accept_bi → read_up_to 读满。
    //（endpoint 克隆共享 Arc 内核——addr/connect 侧保留原值用。）
    let ep_s_task = ep_s.clone();
    let server = tokio::spawn(async move {
        let incoming = ep_s_task.accept().await.expect("accept yields incoming");
        let conn = incoming
            .accept()
            .expect("handshake accepted")
            .await
            .expect("connection established");
        let (_tx, mut rx) = conn.accept_bi().await.expect("server bi");
        let mut buf = vec![0u8; crate::endpoint::ROAMING_PING.len() + 16];
        let n = crate::endpoint::read_up_to(&mut rx, &mut buf)
            .await
            .expect("read_up_to");
        (n, buf)
    });

    // 客户端：直连地址互拨 + 开 bi 流。
    let conn = ep_c
        .connect(ep_s.addr(), crate::endpoint::ROAMING_ALPN.as_bytes())
        .await
        .expect("connect by direct addr");
    let (mut send, _recv) = conn.open_bi().await.expect("client bi");

    // 分两段写，段间睡眠：第二段尚未发出，服务端首读只能拿到前 4 字节。
    send.write_all(&crate::endpoint::ROAMING_PING[..4])
        .await
        .expect("write part1");
    tokio::time::sleep(Duration::from_millis(400)).await;
    send.write_all(&crate::endpoint::ROAMING_PING[4..])
        .await
        .expect("write part2");
    send.finish().expect("finish");

    let (n, buf) = tokio::time::timeout(Duration::from_secs(30), server)
        .await
        .expect("server task deadline")
        .expect("server task ok");
    assert_eq!(
        n,
        crate::endpoint::ROAMING_PING.len(),
        "循环读必须读满 7 字节（单次 read 形态在此必得 4 字节假失败）"
    );
    assert_eq!(&buf[..n], crate::endpoint::ROAMING_PING, "回声字节吻合");

    ep_s.close().await;
    ep_c.close().await;
}
