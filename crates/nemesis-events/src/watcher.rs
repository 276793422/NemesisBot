//! notify RecommendedWatcher 包装：多根递归监听 + 规则热重载时的差分 rearm。
//!
//! notify 回调跑在其自有线程：事件经 bounded tokio channel（容量 1024）进泵。
//! 极端风暴下 channel 满即丢（try_send 失败静默）——事件源丢弃比背压拖垮泵
//! 任务可接受，三闸本就是丢弃语义。只关心 Create/Modify/Remove/Other；
//! Access（编辑器读取等）不算「出事」。
//!
//! `rearm` 差分纪律：只 unwatch 消失的根、只 watch 新增的根——重载时其余根
//! 的 in-flight 事件不断流。watch 失败的根不进差分基准（下次规则重载自动
//! 重试；BUG-20261202-004 之前失败根混进基准、永不重试）。

use notify::{RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// 一条原始 fs 事件（未匹配规则；匹配在 manager 侧做）。
#[derive(Debug, Clone)]
pub struct RawFsEvent {
    pub path: String,
    pub at_ms: u64,
}

/// channel 满丢弃计数（观测面；跨 watcher 重挂存活）。
#[derive(Debug, Default)]
pub struct ChannelStats {
    pub dropped: AtomicU64,
}

impl ChannelStats {
    pub fn dropped_total(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

pub struct FsWatcher {
    watcher: Option<notify::RecommendedWatcher>,
    /// 当前已挂监听的根集合（差分基准）。
    armed: BTreeSet<PathBuf>,
    /// reconcile 告警去重（根消失 / 重挂失败各一次性；条件解除后清除）。
    /// 周期对账若无去重，永久缺席的根会以每周期一条的速率刷 warn
    /// （BUG-20261117-063 同族纪律：告警洪水刷穿 SSE 日志桥）。
    reconcile_warned: BTreeSet<PathBuf>,
    pub stats: Arc<ChannelStats>,
}

impl FsWatcher {
    pub fn new(tx: tokio::sync::mpsc::Sender<RawFsEvent>) -> Result<Self, String> {
        let stats = Arc::new(ChannelStats::default());
        let stats_for_cb = Arc::clone(&stats);
        let watcher =
            notify::recommended_watcher(move |res: Result<notify::Event, notify::Error>| {
                let Ok(ev) = res else {
                    return; // 平台级错误（句柄失效等）：丢弃，无根级语义
                };
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    return; // 读取类事件不是「出事」
                }
                let at_ms = now_ms();
                for p in ev.paths {
                    let item = RawFsEvent {
                        path: p.to_string_lossy().into_owned(),
                        at_ms,
                    };
                    if tx.try_send(item).is_err() {
                        stats_for_cb.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
            .map_err(|e| format!("notify watcher init failed: {e}"))?;
        Ok(Self {
            watcher: Some(watcher),
            armed: BTreeSet::new(),
            reconcile_warned: BTreeSet::new(),
            stats,
        })
    }

    /// 差分挂监听：新增根 watch（递归），消失根 unwatch。单根 watch 失败
    /// （目录尚不存在等）= warn 留痕继续（规则仍有效；失败根**不进**差分
    /// 基准——下次规则重载触发的 rearm 差分会自动重试，目录就绪即挂上）。
    pub fn rearm(&mut self, roots: &BTreeSet<PathBuf>) {
        let Some(w) = self.watcher.as_mut() else {
            return;
        };
        for gone in self.armed.difference(roots) {
            if let Err(e) = w.unwatch(gone) {
                tracing::debug!("[Events] unwatch {:?} note: {e}", gone);
            }
        }
        let mut fresh_armed = BTreeSet::new();
        for fresh in roots.difference(&self.armed) {
            match w.watch(fresh, RecursiveMode::Recursive) {
                Ok(()) => {
                    tracing::info!("[Events] watching {} (recursive)", fresh.display());
                    fresh_armed.insert(fresh.clone());
                }
                Err(e) => tracing::warn!(
                    "[Events] watch {} failed: {e}（不记入已挂基准，下次规则重载自动重试）",
                    fresh.display()
                ),
            }
        }
        // 已挂基准 = 旧基准中仍在本次 roots 的根（挂上过、无需重挂）∪ 本次
        // 新挂成功者。失败根不混入——BUG-20261202-004：此前 `roots.clone()`
        // 把 watch 失败的根也记进差分基准，注释宣称的「目录就绪后重触发
        // 规则重载即挂上」自愈路径实际不存在（重载触发的 rearm 走差分，
        // 失败根已在基准里 → difference 为空 → 永不重试），规则静默死亡
        // （除非删掉规则再加回）。失败根不进基准后，重试频率 = 规则重载
        // 频率（rearm 只在启动与 rules mtime 变化时调用），无热循环风险。
        let still = self
            .armed
            .intersection(roots)
            .cloned()
            .collect::<BTreeSet<_>>();
        self.armed = still.union(&fresh_armed).cloned().collect();
    }

    /// 停机：drop watcher（后台线程随之收）。
    pub fn shutdown(&mut self) {
        if let Some(mut w) = self.watcher.take() {
            let _ = &mut w; // drop 即停
        }
        self.armed.clear();
        self.reconcile_warned.clear();
    }

    /// 周期监听存活对账（BUG-20261205-014）：在监根被外部删除后句柄无痕死亡
    /// 而 armed 基准仍含该根 → rearm 永不重挂；消失根摘基准 + 一次性 warn，
    /// 存活缺席根重挂（兼把 BUG-20261202-004 失败根重试提速到每周期）。
    /// 诚实边界：路径存在但监听内部已死（句柄耗尽等）无 API 可探测。
    /// 细节见 docs/BUG_FIX 同编号文档。
    pub fn reconcile(&mut self, roots: &BTreeSet<PathBuf>) {
        let Some(w) = self.watcher.as_mut() else {
            return; // 已停机：诚实 no-op
        };
        // 臂 1：消失根摘基准（下次对账/重载差分可重挂）。
        let vanished: Vec<PathBuf> = self.armed.iter().filter(|r| !r.exists()).cloned().collect();
        for gone in &vanished {
            if let Err(e) = w.unwatch(gone) {
                tracing::debug!("[Events] reconcile unwatch {:?} note: {e}", gone);
            }
            self.armed.remove(gone);
            if self.reconcile_warned.insert(gone.clone()) {
                tracing::warn!(
                    "[Events] watched root {} vanished（监听已死，摘出基准；目录回来后自动重挂）",
                    gone.display()
                );
            }
        }
        // 臂 2：存活缺席根重挂（差分先收进 Vec——插入 armed 需可变借用，
        // 不能持 difference 迭代借用）。
        let fresh_roots: Vec<PathBuf> = roots.difference(&self.armed).cloned().collect();
        for fresh in &fresh_roots {
            if !fresh.exists() {
                continue; // 目录缺席（004 失败根常态 / 刚摘除未重建）：下周期再试
            }
            match w.watch(fresh, RecursiveMode::Recursive) {
                Ok(()) => {
                    tracing::info!(
                        "[Events] reconcile re-watch {} (recursive)",
                        fresh.display()
                    );
                    self.armed.insert(fresh.clone());
                    self.reconcile_warned.remove(fresh);
                }
                Err(e) => {
                    if self.reconcile_warned.insert(fresh.clone()) {
                        tracing::warn!(
                            "[Events] reconcile watch {} failed: {e}（不进基准，下周期重试）",
                            fresh.display()
                        );
                    }
                }
            }
        }
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
