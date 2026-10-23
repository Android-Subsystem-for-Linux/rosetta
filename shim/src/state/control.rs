//! 编译器与执行端共用的进程内入场 ABI；不属于 guest Frame 或共享协议。
use std::{
    cell::UnsafeCell,
    sync::atomic::{AtomicPtr, AtomicU32},
};

/// 生命周期限于一次原生调用，地址保存在原生 host stack 的固定槽中；生成码
/// 运行时硬件 SP 始终等于该保存帧，出口直接按 SP 读取。cache/current 的
/// 不透明指针分别指向 NativeCache 和当前 Executable 的 AtomicPtr；实际效果
/// 与强所有权都由 runtime 管理，后端只消费布局。
#[repr(C)]
pub(crate) struct NativeControl {
    pub pending: *const AtomicU32,
    pub message: *const AtomicU32,
    pub dispatch: u64,
    pub cache: *const (),
    pub current: *const AtomicPtr<()>,
    /// 只由本次调用的执行线程写；信号处理器不读取。记录取得发布代数后
    /// 已执行 ISB 的进度，不能在 ISB 后重读并提前确认更晚的发布。
    pub seen: UnsafeCell<u64>,
    /// 本线程的会话戳表与本次会话号，语义见 runtime::native::NativeSession。
    pub stamps: *mut [u64; 2],
    pub session: u64,
}

impl NativeControl {
    /// 原生 host 保存帧中持有本次控制块指针的槽，相对生成码运行时的 SP。
    pub const HOST_SLOT: u32 = 264;
    pub const PENDING: usize = core::mem::offset_of!(Self, pending);
    pub const DISPATCH: usize = core::mem::offset_of!(Self, dispatch);
}

// 这些偏移只由实际原生执行端消费，纯后端平台仍共用上面完整的 ABI 布局。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
impl NativeControl {
    pub const MESSAGE: usize = core::mem::offset_of!(Self, message);
    pub const CACHE: usize = core::mem::offset_of!(Self, cache);
    pub const CURRENT: usize = core::mem::offset_of!(Self, current);
    pub const SEEN: usize = core::mem::offset_of!(Self, seen);
    pub const STAMPS: usize = core::mem::offset_of!(Self, stamps);
    pub const SESSION: usize = core::mem::offset_of!(Self, session);
}
