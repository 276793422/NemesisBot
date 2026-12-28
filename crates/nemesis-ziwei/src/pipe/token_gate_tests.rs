//! BUG-20261229-004 回归锁：pipe 握手令牌闸恒时化（BUG-20261226-030/031
//! 同族纪律）。裸 `!=` 换 `verify_token` 恒时比较 + 空 expected 前置闸
//! fail-closed。Windows 形态测试（具名管道）——#[path] 挂独立文件，
//! 非 Windows 编译期消失。

use super::*;
use tokio::net::windows::named_pipe::ClientOptions;

/// fake client 连上并送握手帧，返回（供 server 侧 finish_handshake 对抗）。
async fn fake_client_connect(name: String, token: &str) {
    let mut stream = ClientOptions::new().open(name).unwrap();
    let hello = format!(
        "{{\"proto\":1,\"token\":\"{token}\",\"arch\":\"x64\",\"pid\":{}}}",
        std::process::id()
    );
    stream.write_u32_le(hello.len() as u32).await.unwrap();
    stream.write_all(hello.as_bytes()).await.unwrap();
}

fn unique_pipe_name(tag: &str) -> String {
    format!(
        r"\\.\pipe\nemesis-token-gate-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// 错 token 必须 `TokenMismatch`（比较算法换恒时后判定不变——正确性锁）。
#[tokio::test]
async fn wrong_handshake_token_rejected_token_mismatch() {
    let name = unique_pipe_name("wrong");
    let server = create_server(&name).unwrap();
    let expect = "1234567890abcdef1234567890abcdef";
    let client = tokio::spawn(fake_client_connect(
        name.clone(),
        "ffffffffffffffffffffffffffffffff",
    ));
    let _ = client.await;
    let hs = finish_handshake(server, expect, std::process::id(), "x64").await;
    assert!(
        matches!(hs, Err(PipeError::TokenMismatch)),
        "错 token 必须拒绝，got: {:?}",
        hs.err()
    );
}

/// expected 空 → 拒绝（fail-closed；修复前裸 `!=` 对空==空放行）。
#[tokio::test]
async fn empty_expected_token_fails_closed() {
    let name = unique_pipe_name("empty");
    let server = create_server(&name).unwrap();
    let client = tokio::spawn(fake_client_connect(name.clone(), ""));
    let _ = client.await;
    let hs = finish_handshake(server, "", std::process::id(), "x64").await;
    assert!(
        matches!(hs, Err(PipeError::TokenMismatch)),
        "空 expected 必须 fail-closed（verify_token 空闸纪律），got: {:?}",
        hs.err()
    );
}

/// 正确 token + 正确 pid → 握手通过（恒时化不改变 accept 判定）。
#[tokio::test]
async fn correct_handshake_token_still_accepted() {
    let name = unique_pipe_name("ok");
    let server = create_server(&name).unwrap();
    let token = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let client = tokio::spawn(fake_client_connect(name.clone(), token));
    let _ = client.await;
    let hs = finish_handshake(server, token, std::process::id(), "x64").await;
    assert!(hs.is_ok(), "正确 token 必须放行，got: {:?}", hs.err());
}
