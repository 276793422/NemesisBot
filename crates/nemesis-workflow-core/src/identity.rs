//! 节点身份源抽象（混源计划 B1.4 身份源拆出；B2.2 随执行面 backend 整体
//! 下沉编排核心 crate——纯移动零语义）。

/// 节点身份源抽象（混源计划 B1.4 身份源拆出）。评审署名（Actor::agent）、
/// 缺口清单归属、worker 身份比对、交付账本记账身份全部走它——编排层不再
/// 直读 cluster。装配层注入实现（cluster 适配器 / 测试桩）；返回 `&str`
/// 与既有 `cluster.node_id()` 调用形态逐位同形，消费点零语义漂移。
/// （只供 node_id：评审链消费面清一色 id；展示名是运行时可变 RwLock 面
/// ——`cluster.node_name() -> String`——不在身份接缝供给范围。）
pub trait NodeIdentity: Send + Sync {
    /// 本节点 canonical id（集群 = 节点 id；本地形态 = 同一值的透传）。
    fn node_id(&self) -> &str;
}
