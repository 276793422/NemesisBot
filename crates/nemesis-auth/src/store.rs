//! Auth credential storage.

use crate::token::AuthCredential;
use std::collections::HashMap;
use std::path::Path;
use std::sync::RwLock;

/// On-disk auth credential store.
pub struct AuthStore {
    path: String,
    creds: RwLock<HashMap<String, AuthCredential>>,
}

impl AuthStore {
    /// Create a new store backed by a file.
    pub fn new(path: &str) -> Self {
        let store = Self {
            path: path.to_string(),
            creds: RwLock::new(HashMap::new()),
        };
        if let Err(e) = store.load() {
            // 构造期加载失败不能静默——盘上文件损坏时调用方
            // 只看到空 store，下次 save 会以「空 + 新条目」覆盖盘上残留，
            // 其余 provider 的 token 无声丢失。loud 留痕让损失可追溯。
            tracing::warn!(
                error = %e,
                "[AuthStore] 凭据存储加载失败：{path} 将按空存储继续（下次保存会覆盖盘上残留）"
            );
        }
        store
    }

    /// Save a credential.
    ///
    /// BUG-20261114-058（BUG-20261114-041 同族）：持久化失败必须与 Err
    /// 同路径回滚内存态。旧实现「先 insert、再 persist」失败不回滚——
    /// 内存与盘上真相分叉：save 侧 = 进程重启丢 token（盘上是旧值）；
    /// remove 侧更糟 = **登出僵尸**（内存已清视为已登出，盘上 token 残留，
    /// 重启 load 复活已登出的凭据）。回滚选不可能失败的操作（纯内存
    /// 快照恢复），BUG-041 教训原文。
    ///
    /// BUG-20261201-135：写前盘上真相重同步（[`Self::resync_from_disk_locked`]）——
    /// 内存快照可能因跨进程写入漂移（`auth login` 的 OAuth 交互窗口可达
    /// 分钟级），窗口内另一终端落盘的凭据会被本进程陈旧快照的 persist
    /// 无声覆盖。
    pub fn save(&self, provider: &str, cred: AuthCredential) -> Result<(), String> {
        let mut creds = self.creds.write().unwrap();
        self.resync_from_disk_locked(&mut creds);
        let prev = creds.insert(provider.to_string(), cred);
        if let Err(e) = self.persist_guarded(&creds) {
            match prev {
                Some(old) => {
                    creds.insert(provider.to_string(), old);
                }
                None => {
                    creds.remove(provider);
                }
            }
            return Err(e);
        }
        Ok(())
    }

    /// Get a credential.
    pub fn get(&self, provider: &str) -> Option<AuthCredential> {
        self.creds.read().unwrap().get(provider).cloned()
    }

    /// Remove a credential.（失败回滚同 [`Self::save`]，登出僵尸面。）
    ///
    /// BUG-20261201-135：写前盘上真相重同步同 [`Self::save`]——窗口内
    /// 外部落盘的其余凭据不得被本进程陈旧快照的 persist 抹掉。
    pub fn remove(&self, provider: &str) -> Result<(), String> {
        let mut creds = self.creds.write().unwrap();
        self.resync_from_disk_locked(&mut creds);
        let prev = creds.remove(provider);
        if let Err(e) = self.persist_guarded(&creds) {
            if let Some(old) = prev {
                creds.insert(provider.to_string(), old);
            }
            return Err(e);
        }
        Ok(())
    }

    /// List all providers (sorted — user-visible listings must be
    /// deterministic, not HashMap iteration order).
    pub fn list_providers(&self) -> Vec<String> {
        let mut providers: Vec<String> = self.creds.read().unwrap().keys().cloned().collect();
        providers.sort();
        providers
    }

    /// Delete all credentials by removing the store file.
    /// Mirrors Go DeleteAllCredentials.
    ///
    /// BUG-20261123-029：删除必须在写锁临界区内完成。旧实现先删盘上文件、
    /// 后拿写锁清内存，两步之间存在 TOCTOU 窗口：并发 save（token 刷新
    /// 路径）会在窗口内 persist 把凭据重新写回盘上，delete_all 返回成功
    /// 后盘上仍有凭据残留，重启 load 复活「已登出」的 token（登出僵尸的
    /// 文件形态，与 save/remove 回滚纪律防的内存形态同族）。挪进写锁后
    /// 与 save/remove/persist_guarded 完全串行化，窗口消失；删除失败回滚
    /// 内存快照（对齐本文件 save/remove 的失败回滚纪律：内存与盘上真相
    /// 不分叉）。
    pub fn delete_all(&self) -> Result<(), String> {
        let mut creds = self.creds.write().unwrap();
        let snapshot = creds.clone();
        creds.clear();
        let path = Path::new(&self.path);
        let result = if path.exists() {
            // BUG-20261123-018：凭据库文件删除走 fsutil 退避重试（AV/索引器
            // 瞬时句柄 Windows 常态；文件每次 save 都重写，单发失败概率高），
            // 耗尽才报错。
            nemesis_utils::fsutil::remove_file_retry(path)
                .map_err(|e| format!("delete auth file: {e}"))
        } else {
            Ok(())
        };
        if let Err(e) = result {
            *creds = snapshot;
            return Err(e);
        }
        Ok(())
    }

    /// 盘上真相重同步（BUG-20261201-135；写路径 save/remove 在写锁内
    /// 调用）：内存快照可能因**跨进程**写入漂移——`auth login` 的 OAuth
    /// 交互窗口可达分钟级（browser 5 分钟 / device 15 分钟 deadline），
    /// 期间另一终端登录（如 paste-token）落盘的凭据，会被本进程构造期
    /// 快照的 persist 无声覆盖（凭据丢失，与 BUG-20261114-058 /
    /// BUG-20261123-029 防的「内存与盘上真相分叉」同族，只是分叉源是
    /// 外部进程而非本进程失败）。
    ///
    /// 磁盘可读 → 以盘上为准**整体替换**内存：本进程每个变更 op 都立即
    /// persist，盘上内容 = 内存自身的最后状态，替换对本进程是 no-op；
    /// 漂移只来自外部写入，替换即纠正。**替换而非合并**——合并会让外部
    /// 已 remove 的条目被本进程陈旧内存复活（登出僵尸的文件形态，
    /// BUG-20261123-029 同族）。文件不存在 → 视为空（与 [`Self::load`]
    /// 语义一致：delete_all 后本进程的写不复活已清空凭据）。读/解析
    /// 失败 → 保持现状 + warn（构造期 loud 行为同向：不能纠正就留痕，
    /// 不放大失败面——损坏文件下的 save 覆盖语义维持 BUG-039 拍板不变）。
    fn resync_from_disk_locked(&self, creds: &mut HashMap<String, AuthCredential>) {
        let path = Path::new(&self.path);
        if !path.exists() {
            creds.clear();
            return;
        }
        let data = match std::fs::read_to_string(path) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "[AuthStore] 写前盘上真相重同步读取失败，按内存快照继续"
                );
                return;
            }
        };
        match serde_json::from_str(&data) {
            Ok(fresh) => *creds = fresh,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "[AuthStore] 写前盘上真相重同步解析失败，按内存快照继续"
                );
            }
        }
    }

    fn load(&self) -> Result<(), String> {
        if !Path::new(&self.path).exists() {
            return Ok(());
        }
        let data =
            std::fs::read_to_string(&self.path).map_err(|e| format!("read auth store: {}", e))?;
        let creds: HashMap<String, AuthCredential> =
            serde_json::from_str(&data).map_err(|e| format!("parse auth store: {}", e))?;
        *self.creds.write().unwrap() = creds;
        Ok(())
    }

    /// 序列化 + 原子落盘。调用方必须已持 write guard 并传入 map 引用——
    /// 旧 `persist()` 自取 read lock，在 save/remove 持 write guard 期间
    /// 调用会同线程锁升级死锁；改为显式传参后，序列化在写锁内完成
    /// （快照一致性：并发 save 不可能把互相交叠的中间态写进盘文件），
    /// 也使失败回滚能在同一 guard 下恢复 prev。写文件期间持写锁 =
    /// 写者串行化，token 存储写频极低，可接受。
    fn persist_guarded(&self, creds: &HashMap<String, AuthCredential>) -> Result<(), String> {
        let data = serde_json::to_string_pretty(creds).map_err(|e| format!("serialize: {}", e))?;
        // auth.json 存 OAuth access/refresh token（bearer
        // 凭据），落盘必须原子写 + 0o600（对齐 TrustStore 的纪律）。
        // 此前裸 std::fs::write 非原子：进程中断撕裂 = 半截 JSON，构造期
        // load 失败（现在会 loud）→ 空 store → 下次 save 覆盖即全量丢失；
        // 且默认权限在 Unix 下按 umask 常为 0644 世界可读。
        // write_file_atomic 自带父目录创建，错误统一 "atomic write..." 前缀。
        nemesis_utils::write_file_atomic(&self.path, data.as_bytes(), 0o600)
            .map_err(|e| format!("write: {e}"))
    }
}

#[cfg(test)]
mod tests;
