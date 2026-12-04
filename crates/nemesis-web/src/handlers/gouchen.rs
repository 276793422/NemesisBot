//! 勾陈大帝系统 WSAPI（P0.5 消费轮，`gouchen` feature 门控）——`gouchen.*`
//! 命令薄代理。
//!
//! **零业务逻辑**：目前唯一命令 `status` = 调注入探针 → JSON 透传。通用
//! 原生插件装载器住在 nemesisbot（本 crate 依赖方向够不到），装载态经
//! 静态槽 [`STATUS_PROBE`] 注入反转（mail 热装载闭包同款先例）——探针内部
//! = 装载器注册表快照 + `np_status` FFI（loader 侧自守 spawn_blocking
//! 纪律，本模块零 FFI 面）。
//!
//! 三态语义（前端空态横幅数据源）：
//! - 槽空（gouchen feature 未编译进本构建 / 非 gateway 装配形态）=
//!   `{"loaded": false, "hint": 未编译兜底文案}`；
//! - 探针在但报 Err（DLL 缺席 / 名册开关停用 / 装载失败）= Err 文本透传
//!   为 hint（gateway 侧产精确原因）；
//! - 探针 Ok = 装载快照透传 + `loaded: true`（不覆盖插件自报字段）。
//!
//! 页面/工具面后续充实（P1 起）沿本模块扩命令；agent 侧工具面走
//! `gouchen_` 前缀经通用工具桥注册，与本 WSAPI 模块互不相干。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::ws_router::{ModuleHandler, RequestContext};

/// 探针闭包：Ok = 装载态 payload（handler 补 `loaded: true`）；Err =
/// 未装载精确原因（页面横幅 hint）。FFI 在闭包内自守 spawn_blocking——
/// 本模块直接 await，不再包一层。
pub type StatusProbeFn = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send>>
        + Send
        + Sync,
>;

static STATUS_PROBE: parking_lot::RwLock<Option<StatusProbeFn>> = parking_lot::RwLock::new(None);

/// 注入状态探针（gateway 装配点，gouchen feature 构建内恰一次）。
pub fn set_status_probe(f: StatusProbeFn) {
    *STATUS_PROBE.write() = Some(f);
}

/// 未注入兜底文案（feature 未编译 / 非 gateway 装配形态）。
const UNINJECTED_HINT: &str =
    "勾陈模块未编译进本构建（gouchen feature）或探针未注入（非 gateway 装配形态）";

#[cfg(test)]
pub(crate) fn reset_status_probe_for_test() {
    *STATUS_PROBE.write() = None;
}

pub struct GouchenHandler;

#[async_trait::async_trait]
impl ModuleHandler for GouchenHandler {
    fn module_name(&self) -> &str {
        "gouchen"
    }

    fn commands(&self) -> &'static [&'static str] {
        &["status"]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        _data: Option<serde_json::Value>,
        _ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        if cmd == "status" {
            // 块作用域内克隆 Arc 即丢 guard——match 眺望值临时会活到整个
            // match 结束，guard 跨 await = future 非 Send（编译 loud 拒）。
            let probe = { STATUS_PROBE.read().clone() };
            return match probe {
                None => Ok(Some(serde_json::json!({
                    "loaded": false,
                    "hint": UNINJECTED_HINT,
                }))),
                Some(probe) => match probe().await {
                    Ok(mut v) => {
                        v["loaded"] = serde_json::json!(true);
                        Ok(Some(v))
                    }
                    Err(reason) => Ok(Some(serde_json::json!({
                        "loaded": false,
                        "hint": reason,
                    }))),
                },
            };
        }
        Err(format!("unknown command: gouchen.{}", cmd))
    }
}

#[cfg(all(test, feature = "gouchen"))]
mod tests;
