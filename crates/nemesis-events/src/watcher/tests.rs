use super::*;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

fn make_watcher() -> (FsWatcher, tokio::sync::mpsc::Receiver<RawFsEvent>) {
    let (tx, rx) = tokio::sync::mpsc::channel(1024);
    (FsWatcher::new(tx).unwrap(), rx)
}

fn roots(paths: &[&str]) -> BTreeSet<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

#[tokio::test]
async fn lifecycle_rearm_diff_and_shutdown() {
    let (mut w, _rx) = make_watcher();
    // 差分挂监听：只新增/只移除，重挂幂等
    w.rearm(&roots(&["."]));
    w.rearm(&roots(&["."]));
    assert_eq!(w.armed.len(), 1);
    let dir = tempfile::tempdir().unwrap();
    w.rearm(&roots(&[".", dir.path().to_str().unwrap()]));
    assert_eq!(w.armed.len(), 2);
    w.rearm(&roots(&["."]));
    assert_eq!(w.armed.len(), 1);
    w.shutdown();
    assert!(w.watcher.is_none());
    assert!(w.armed.is_empty());
    w.shutdown(); // 幂等
}

#[tokio::test]
async fn fs_event_flows_through_channel() {
    let (mut w, mut rx) = make_watcher();
    let dir = tempfile::tempdir().unwrap();
    w.rearm(&roots(&[dir.path().to_str().unwrap()]));
    // 真实落一个文件 → Create 事件应经 channel 到达（Access 类事件已被过滤）
    std::fs::write(dir.path().join("hello.txt"), "x").unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("5s 内未收到 fs 事件（notify 语义异常）")
        .expect("channel 提前关闭");
    assert!(got.path.ends_with("hello.txt"), "实际收到: {}", got.path);
    assert!(got.at_ms > 0);
    w.shutdown();
}

/// BUG-20261202-004 回归锁：watch 失败的根不得进差分基准——此前失败根混进
/// armed，注释宣称的「目录就绪后重触发规则重载即挂上」自愈路径实际不存在
/// （重载触发的 rearm 差分为空、永不重试，规则静默死亡）。断言：失败根不
/// 在 armed、成功根照常；目录创建后同集合 rearm（模拟规则重载）→ 重试挂上。
#[tokio::test]
async fn rearm_failed_root_retried_on_next_reload() {
    let (mut w, _rx) = make_watcher();
    let real = tempfile::tempdir().unwrap();
    let ghost = real.path().join("created-later");
    assert!(!ghost.exists(), "ghost 路径必须先不存在");
    let mut set = BTreeSet::new();
    set.insert(real.path().to_path_buf());
    set.insert(ghost.clone());
    w.rearm(&set);
    assert!(
        !w.armed.contains(&ghost),
        "watch 失败的根不得记入差分基准（否则永不重试）"
    );
    assert!(w.armed.contains(real.path()), "成功根照常记入基准");
    // 目录就绪 + 规则重载（同集合 rearm）→ 差分命中失败根 → 重试挂上。
    std::fs::create_dir(&ghost).unwrap();
    w.rearm(&set);
    assert!(
        w.armed.contains(&ghost),
        "目录就绪后规则重载触发的 rearm 必须把失败根挂上"
    );
    w.shutdown();
}

#[test]
fn now_ms_monotonic_enough() {
    let a = now_ms();
    let b = now_ms();
    assert!(b >= a);
    assert!(b > 1_700_000_000_000); // 2023 后（系统时钟 sanity）
}
