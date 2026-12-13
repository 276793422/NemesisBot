//! 流程域（域收敛批0 2026-12-11）：flow 引擎/原语/connector 工具/workflow 安全执行件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 行动代理：connector_find / connector_invoke 动态工具
/// 对——注册表发现 + 按 connector.toml 声明执行（op_override 投影风险、
/// 统一回执、预算护栏、三绑定 http/tool/action）。模块本体零 security
/// 依赖（SecurityPlugin 槽位 cfg 内联，security 关 = None = 无闸直连），
/// 可独立编译——`connector demo` 在无 security 构建下照常四幕（幕 1 诚实
/// 跳过语义）；**agent 工具供给**的 security 闸在 agent_factory 注册点
/// （无 security 组合无 connector 工具供给面）。`connectors` feature 门控
/// ——nemesis-connectors 整包随它进出（连带 nemesis-security）。
#[cfg(feature = "connectors")]
pub(crate) mod connector_tools;

/// 插件流程扩展：宿主侧 flow 引擎——面板插件 `[[flow.template]]` 剧本
/// 的推进者（六类 step 原语绑定既有件：connector 取数 / board 落单 /
/// agent_fixloop / 回归验收 / publish 发布 / dossier 报告；磁盘实例账本 +
/// `flow://` 代答面 + manual gate 卡点 + estop 冻结）。门控 =
/// plugins-wasm（manifest [[flow]] 段来源 + 代答桥；该 feature 已蕴含
/// security）+ board（BoardStore/TaskOrigin）+ connectors（connector 执行
/// 通路）——与 publish 消费点同闸。
#[cfg(all(feature = "plugins-wasm", feature = "board", feature = "connectors"))]
pub(crate) mod flow_engine;

/// flow 原语层（R8 复评整改）：flow 引擎与 publish 骨架共同消费的纯原语
/// （token 渲染 / 外链闸 / 比较式 / JSON path / plugin 出参四态）——零
/// WASM 依赖，门控取两消费方公共交集（board+connectors），publish 在无
/// WASM 裁剪组合下可编译。见 [`crate::flow::flow_proto`] 模块文档。
#[cfg(all(feature = "board", feature = "connectors"))]
pub(crate) mod flow_proto;

// workflow 安全执行通道 gateway 实现回归锁（A 批；identity→RequestContext
// e2e / 失败映射 / upgrade 停机窗口诚实报错）。
#[cfg(feature = "workflow")]
pub(crate) mod workflow_secure_executor;

// workflow 安全执行通道 gateway 实现回归锁（A 批；identity→RequestContext
// e2e / 失败映射 / upgrade 停机窗口诚实报错）。
#[cfg(all(test, feature = "workflow"))]
pub(crate) mod workflow_secure_executor_tests;
