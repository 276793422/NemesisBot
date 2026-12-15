//! 全局擦零分配器（vault 内存擦除五层，PLAN 2026-12-14 §五.2）。
//!
//! `#[global_allocator]` 挂 System 的薄包装：**dealloc 前对整块内存
//! volatile 覆写零**（`zeroize::Zeroize`——编译器不得把 volatile 写优化掉、
//! 不得假设未写）。作用：进程堆上**所有**被释放的内存都先擦零再归还——
//! ① vault 显式持有物之外的 ② config/provider 结构 api_key String、
//! ③ reqwest/serde 等三方内部堆残留，free 时点由本层兜底擦零。
//!
//! 边界（诚实声明，见交付报告）：
//! - 只管 **free 时点**——活着的分配（如 model_list 常驻 api_key）不受
//!   影响（形态②活窗口挂账，由内存形态清单持续跟踪）。
//! - `realloc` 走 GlobalAlloc 默认实现（alloc+copy+dealloc），旧块照样
//!   经本层 dealloc 擦零，无需额外处理。
//! - 栈瞬时/寄存器残留（形态⑤）、env 块原件（形态④）、swap 历史页
//!   （形态⑥）不在本层射程——软件物理上限。
//! - 开销：每次 free 多一趟 volatile 写（近似 memset，编译器不可消除）。
//!   agent-bench 有 secure-alloc on/off 墙钟对照门禁；IoT 极小构建经
//!   customize 关闭（`secure-alloc` feature）。
//!
//! 仅 nemesisbot bin crate 可挂 `#[global_allocator]`（每二进制一个）；
//! 库 crate（nemesis-security 三层等）不受本层控制，其擦零由各自
//! Zeroizing 包装自担。

use std::alloc::{GlobalAlloc, Layout};
use zeroize::Zeroize;

pub struct ZeroizingAlloc<A>(pub A);

unsafe impl<A: GlobalAlloc> GlobalAlloc for ZeroizingAlloc<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY：委托 System，契约同 GlobalAlloc::alloc。
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY：dealloc 只会收到本分配器 alloc 返回的有效指针+原 layout
        //（GlobalAlloc 契约）。size()==0（ZST）跳过擦零——零长度切片引用
        // 要求指针非空且对齐，ZST 的 dangling 指针不必满足；跳过分支对
        // 分支预测零成本。
        if layout.size() > 0 {
            // SAFETY：size>0 ⇒ ptr 是本分配器返回的活跃块（GlobalAlloc 契约）。
            unsafe {
                std::slice::from_raw_parts_mut(ptr, layout.size()).zeroize();
            }
        }
        // SAFETY：契约同上，擦零后释放。
        unsafe { self.0.dealloc(ptr, layout) }
    }
}

#[cfg(feature = "secure-alloc")]
#[global_allocator]
static GLOBAL: ZeroizingAlloc<std::alloc::System> = ZeroizingAlloc(std::alloc::System);
