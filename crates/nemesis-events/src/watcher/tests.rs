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

/// BUG-20261205-014 回归锁（臂 1）：挂上后被外部删除的在监根——notify 以
/// FILE_SHARE_DELETE 打开不钉目录（删除放行、句柄失效），armed 差分基准
/// 仍含该根 → rearm 永不重挂（规则静默死亡）。reconcile 必须：摘出基准 +
/// warn 一次性（周期对账不刷屏）。
#[tokio::test]
async fn reconcile_drops_vanished_root_and_warns_once() {
    let (mut w, _rx) = make_watcher();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    w.rearm(&roots(&[root.to_str().unwrap()]));
    assert!(w.armed.contains(&root));
    // 外部删除（在监状态；notify 不钉目录——fs_watcher 家族回归锁实证）
    std::fs::remove_dir_all(&root).unwrap();
    w.reconcile(&roots(&[root.to_str().unwrap()]));
    assert!(
        !w.armed.contains(&root),
        "消失根必须摘出差分基准（否则 rearm 永不重挂）"
    );
    assert!(
        w.reconcile_warned.contains(&root),
        "消失根须留一次性告警标记"
    );
    // 二次对账：幂等（不重复变化、告警标记去重不膨胀）
    w.reconcile(&roots(&[root.to_str().unwrap()]));
    assert!(!w.armed.contains(&root));
    assert_eq!(w.reconcile_warned.len(), 1, "告警一次性：二次对账不加标记");
    w.shutdown();
}

/// BUG-20261205-014 回归锁（臂 2 + 事件流）：不在基准且路径存在的根，
/// reconcile 立即重挂，且重挂后事件真实可达（证明修复的是「监听死亡」
/// 而非只改账本）。B 用独立根（不能嵌套在已监听的 A 内——嵌套路径的事件
/// 可经 A 的递归监听到达，断言失去分辨力）。
#[tokio::test]
async fn reconcile_rewatches_fresh_root_and_events_flow() {
    let (mut w, mut rx) = make_watcher();
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    // 只挂 A；B 已存在但从未挂监听（= 消失重建根 / 004 失败根就绪后的形态：
    // 在 roots、不在 armed、路径存在）
    w.rearm(&roots(&[dir_a.path().to_str().unwrap()]));
    assert!(!w.armed.contains(dir_b.path()));
    let mut want = roots(&[dir_a.path().to_str().unwrap()]);
    want.insert(dir_b.path().to_path_buf());
    w.reconcile(&want);
    assert!(
        w.armed.contains(dir_b.path()),
        "存活缺席根必须被 reconcile 重挂"
    );
    // 重挂后事件真实可达（只能经 B 的新监听——A 的递归监听盖不到独立的 B）
    std::fs::write(dir_b.path().join("hello.txt"), "x").unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("5s 内未收到 fs 事件（reconcile 重挂未生效）")
        .expect("channel 提前关闭");
    assert!(got.path.ends_with("hello.txt"), "实际收到: {}", got.path);
    w.shutdown();
}

/// BUG-20261205-014 边界：roots 中路径缺席的根（004 失败根常态）——
/// reconcile 不尝试 watch、不进基准、不误清告警标记。
#[tokio::test]
async fn reconcile_skips_missing_roots_without_watch() {
    let (mut w, _rx) = make_watcher();
    let real = tempfile::tempdir().unwrap();
    let ghost = real.path().join("still-missing");
    assert!(!ghost.exists());
    w.rearm(&roots(&[real.path().to_str().unwrap()]));
    w.reconcile(&roots(&[
        real.path().to_str().unwrap(),
        ghost.to_str().unwrap(),
    ]));
    assert!(!w.armed.contains(&ghost), "缺席根不得进基准");
    assert!(w.armed.contains(real.path()), "存活根不受影响");
    assert!(
        !w.reconcile_warned.contains(&ghost),
        "缺席根走 continue 快臂，不留告警（004 rearm 已留痕）"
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
