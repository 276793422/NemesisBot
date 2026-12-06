//! vault secret_get 消费（批次 D——提交通道凭据取回）。
//!
//! 宿主 v4 尾插 `secret_get` 槽的插件侧调用包装（judge.rs 同款纪律）：
//! 槽缺席 = 诚实拒（不做静默降级——提交通道配置了凭据别名却拿不到原文，
//! 提交出去的是占位符文本，宁可诚实失败）；字符串指针两种情况都归插件
//! 所有，读后必经 free_string 归还。

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};

use crate::host_services::HostServices;

/// vault 别名命名空间前缀。宿主注册名是 `plugin_gouchen`（装载登记名/
/// 配置键名；裸名 `gouchen` 只是工具前缀）——宿主 VaultStore 按
/// `plugin/<注册名>/` 强制，插件侧同前缀预检（宿主侧仍是权威，越界
/// 别名宿主诚实拒）。
pub const ALIAS_PREFIX: &str = "plugin/plugin_gouchen/";

/// vault 取回失败分类（flag_submit/channel_test 的诚实失败面消费）。
#[derive(Debug, Clone, PartialEq)]
pub enum VaultFail {
    /// 槽缺席（旧宿主版本）。
    NotWired,
    /// 别名不存在（操作员还没把凭据存进 vault）。
    AliasMissing,
    /// vault 不可用（未接线/锁定/IO）。
    Unavailable(String),
    /// 参数被宿主拒（-1——组装侧缺陷，loud 修）。
    Invalid(String),
}

impl VaultFail {
    /// 操作员可读的失败文案（不泄别名外的任何凭据信息）。
    pub fn message(&self, alias: &str) -> String {
        match self {
            VaultFail::NotWired => {
                "宿主未接线 vault（secret_get 槽缺席）——旧宿主版本，无法取回提交凭据".to_string()
            }
            VaultFail::AliasMissing => format!("vault 别名不存在: {alias}（先经 vault 存入凭据）"),
            VaultFail::Unavailable(d) => format!("vault 不可用: {d}"),
            VaultFail::Invalid(d) => format!("vault 取回参数被拒（组装侧缺陷）: {d}"),
        }
    }
}

/// 读宿主返回的字符串指针并归还（两种情况都归插件所有——契约明文必须
/// free_string；null = 无细节，None）。
fn read_and_free(host: &HostServices, out: *mut c_char) -> Option<String> {
    if out.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(out) }
        .to_string_lossy()
        .into_owned();
    if let Some(free) = host.free_string {
        free(out);
    }
    Some(s)
}

/// 别名命名空间预检（非空 + 本插件前缀；宿主侧是权威，这里是 UX 提前量
/// ——配置面写错别名在 channel_set 就被拦，不等到提交现场）。
pub fn alias_valid(alias: &str) -> bool {
    alias.starts_with(ALIAS_PREFIX) && alias.len() > ALIAS_PREFIX.len()
}

/// 调宿主 `secret_get` 取回秘密原文（同步——vault 是进程内解锁读，毫秒级；
/// 不涉网络与模型）。
pub fn host_secret_get(host: &HostServices, alias: &str) -> Result<String, VaultFail> {
    let Some(f) = host.secret_get else {
        return Err(VaultFail::NotWired);
    };
    if !alias_valid(alias) {
        return Err(VaultFail::Invalid(format!(
            "别名必须带本插件命名空间前缀 {ALIAS_PREFIX}"
        )));
    }
    let alias_c =
        CString::new(alias).map_err(|_| VaultFail::Invalid("alias 含 NUL".to_string()))?;
    let name_c = CString::new(crate::PLUGIN_NAME)
        .map_err(|_| VaultFail::Invalid("plugin_name 含 NUL".to_string()))?;
    let mut out: *mut c_char = std::ptr::null_mut();
    let ret: c_int = f(name_c.as_ptr(), alias_c.as_ptr(), &mut out);
    match ret {
        0 => read_and_free(host, out)
            .ok_or_else(|| VaultFail::Invalid("成功返回但秘密为空（null）".to_string())),
        -1 => {
            let detail = read_and_free(host, out).unwrap_or_default();
            Err(VaultFail::Invalid(detail))
        }
        -3 => {
            let _ = read_and_free(host, out);
            Err(VaultFail::AliasMissing)
        }
        -4 => {
            let detail =
                read_and_free(host, out).unwrap_or_else(|| "vault 未接线/锁定/IO 失败".to_string());
            Err(VaultFail::Unavailable(detail))
        }
        other => {
            let detail = read_and_free(host, out).unwrap_or_default();
            Err(VaultFail::Invalid(format!(
                "宿主返回未知码 {other}: {detail}"
            )))
        }
    }
}

#[cfg(test)]
mod tests;
