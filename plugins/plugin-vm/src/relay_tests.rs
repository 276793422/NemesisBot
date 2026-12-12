//! 中继会话泵、C ABI 幂等生命周期、审计 JSON 与 build.rs 回归锁
//! （BUG-20261213-023 / BUG-20261213-024）。

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

async fn tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (client, server) = tokio::try_join!(TcpStream::connect(addr), async {
        listener.accept().await.map(|(s, _)| s)
    })
    .unwrap();
    (client, server)
}

async fn send_frame(stream: &mut TcpStream, data: &[u8]) {
    stream
        .write_all(&(data.len() as u32).to_be_bytes())
        .await
        .unwrap();
    stream.write_all(data).await.unwrap();
}

async fn recv_frame(stream: &mut TcpStream) -> Vec<u8> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await.unwrap();
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await.unwrap();
    buf
}

/// BUG-20261213-023 回归锁（核心）：VNC 侧断开而网关侧静默不发帧时，
/// 双向泵必须立即退出并关闭网关套接字（旧 `tokio::join!` 借用 `&mut sock_write`
/// 永不发 FIN，导致会话任务与网关槽位永久死锁泄漏）。
#[tokio::test]
async fn vnc_close_terminates_pump_and_notifies_gateway_eof() {
    let (mut gw_client, gw_server) = tcp_pair().await;
    let (vnc_client, mut vnc_server) = tcp_pair().await;

    let (sr, sw) = gw_server.into_split();
    let (vr, vw) = vnc_client.into_split();
    let pump = tokio::spawn(pump_session(sr, sw, vr, vw, true));

    // 先验证正常下行转发在位。
    vnc_server.write_all(b"RFB 003.008\n").await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), recv_frame(&mut gw_client))
        .await
        .expect("应收到 VNC 下行帧");
    assert_eq!(got, b"RFB 003.008\n");

    // VNC 侧关闭，网关侧保持静默不发任何字节。
    drop(vnc_server);

    tokio::time::timeout(Duration::from_secs(2), pump)
        .await
        .expect("VNC 断连后泵必须在有界时间内退出（不得死锁）")
        .unwrap();

    // 网关侧必须立即观察到 EOF。
    let mut probe = [0u8; 16];
    let n = tokio::time::timeout(Duration::from_secs(2), gw_client.read(&mut probe))
        .await
        .expect("网关侧必须收到关闭通知（EOF）")
        .unwrap();
    assert_eq!(n, 0, "VNC 断连后网关读端应返回 EOF");
}

/// BUG-20261213-023 回归锁（反向半关闭）：网关侧断开而 VNC 侧保持静默不发字节时，
/// 双向泵必须立即退出并关闭 VNC 连接。
#[tokio::test]
async fn gateway_close_terminates_pump_even_when_vnc_is_silent() {
    let (gw_client, gw_server) = tcp_pair().await;
    let (vnc_client, mut vnc_server) = tcp_pair().await;

    let (sr, sw) = gw_server.into_split();
    let (vr, vw) = vnc_client.into_split();
    let pump = tokio::spawn(pump_session(sr, sw, vr, vw, false));

    // 网关侧关闭，VNC 侧静默不发字节也不主动关闭。
    drop(gw_client);

    tokio::time::timeout(Duration::from_secs(2), pump)
        .await
        .expect("网关断连后泵必须在有界时间内退出")
        .unwrap();

    let mut probe = [0u8; 16];
    let n = tokio::time::timeout(Duration::from_secs(2), vnc_server.read(&mut probe))
        .await
        .expect("VNC 侧必须观察到 EOF")
        .unwrap();
    assert_eq!(n, 0);
}

/// readonly 丢弃 RFB 写类消息（4/5/6）但放行读类消息（3）；rw 全量透传。
#[tokio::test]
async fn readonly_drops_write_messages_and_rw_forwards_them() {
    // ---- ro 模式 ----
    {
        let (mut gw_client, gw_server) = tcp_pair().await;
        let (vnc_client, mut vnc_server) = tcp_pair().await;
        let (sr, sw) = gw_server.into_split();
        let (vr, vw) = vnc_client.into_split();
        let pump = tokio::spawn(pump_session(sr, sw, vr, vw, true));

        send_frame(&mut gw_client, &[4, 1, 0, 0]).await; // KeyEvent -> dropped
        send_frame(&mut gw_client, &[5, 0, 0, 1]).await; // PointerEvent -> dropped
        send_frame(&mut gw_client, &[6, 0, 0, 0]).await; // ClientCutText -> dropped
        send_frame(&mut gw_client, &[3, 0, 0, 0]).await; // FramebufferUpdateRequest -> forwarded

        let mut got = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(2), vnc_server.read_exact(&mut got))
            .await
            .expect("应收到非写类帧")
            .unwrap();
        assert_eq!(got, [3, 0, 0, 0]);

        drop(gw_client);
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .unwrap()
            .unwrap();
    }

    // ---- rw 模式 ----
    {
        let (mut gw_client, gw_server) = tcp_pair().await;
        let (vnc_client, mut vnc_server) = tcp_pair().await;
        let (sr, sw) = gw_server.into_split();
        let (vr, vw) = vnc_client.into_split();
        let pump = tokio::spawn(pump_session(sr, sw, vr, vw, false));

        send_frame(&mut gw_client, &[4, 1, 0, 0]).await;
        let mut got = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(2), vnc_server.read_exact(&mut got))
            .await
            .expect("rw 模式应透传写类帧")
            .unwrap();
        assert_eq!(got, [4, 1, 0, 0]);

        drop(gw_client);
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .unwrap()
            .unwrap();
    }
}

/// BUG-20261213-023：审计 JSON 必须经 serde_json 序列化，含单引号/双引号/中文/换行
/// 时仍为严格合法 JSON（旧 `{:?}` 产出 `\'` 非法转义）。
#[test]
fn audit_detail_is_valid_json_for_special_chars() {
    let open = session_open_detail("sess'1\n", "代理\"a\\b", "ro");
    let v: serde_json::Value = serde_json::from_str(&open)
        .unwrap_or_else(|e| panic!("session_open 审计串非法 JSON: {open} ({e})"));
    assert_eq!(v["session_id"], "sess'1\n");
    assert_eq!(v["agent_id"], "代理\"a\\b");
    assert_eq!(v["mode"], "ro");

    let close = session_close_detail("sess'1\n");
    let v2: serde_json::Value = serde_json::from_str(&close)
        .unwrap_or_else(|e| panic!("session_close 审计串非法 JSON: {close} ({e})"));
    assert_eq!(v2["session_id"], "sess'1\n");
}

/// BUG-20261213-023：重复 init 必须真幂等（返回同一监听端口、不重复建 listener/runtime）；
/// free 幂等；free 后可重新 init。
#[test]
fn init_is_idempotent_and_free_allows_reinit() {
    let vtable = HostVmDisplayVTable {
        abi_version: HOST_VM_DISPLAY_ABI_VERSION,
        log: None,
        get_workspace_dir: None,
        display_port_query: None,
        audit_event: None,
    };
    let mut info1 = PluginVmInfo {
        plugin_abi_version: 0,
        listen_port: 0,
    };
    let mut info2 = PluginVmInfo {
        plugin_abi_version: 0,
        listen_port: 0,
    };

    unsafe {
        // 先确保干净态。
        plugin_vm_display_free();
        assert_eq!(plugin_vm_display_init(&vtable, &mut info1), 0);
        assert!(info1.listen_port > 0);
        assert_eq!(info1.plugin_abi_version, HOST_VM_DISPLAY_ABI_VERSION);

        // 第二次 init：复用既有状态，返回同一端口。
        assert_eq!(plugin_vm_display_init(&vtable, &mut info2), 0);
        assert_eq!(
            info2.listen_port, info1.listen_port,
            "重复 init 必须返回同一端口，不得泄露新 listener/runtime"
        );

        // free 幂等。
        plugin_vm_display_free();
        plugin_vm_display_free();

        // free 后再 init 应可正常重启。
        let mut info3 = PluginVmInfo {
            plugin_abi_version: 0,
            listen_port: 0,
        };
        assert_eq!(plugin_vm_display_init(&vtable, &mut info3), 0);
        assert!(info3.listen_port > 0);
        plugin_vm_display_free();
    }
}

/// BUG-20261213-024 内容锁：build.rs 必须无条件发射 `rerun-if-env-changed=NMB_VM_REQUIRE_RESOURCES`，
/// 防止增量缓存绕过 release fail-closed 出包闸。
#[test]
fn build_rs_declares_require_resources_env_rerun() {
    let src = include_str!("../build.rs");
    assert!(
        src.contains("cargo:rerun-if-env-changed=NMB_VM_REQUIRE_RESOURCES"),
        "plugins/plugin-vm/build.rs 必须声明 cargo:rerun-if-env-changed=NMB_VM_REQUIRE_RESOURCES"
    );
}
