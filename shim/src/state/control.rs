//! 编译器与执行端共用的进程内入场 ABI；不属于 guest Frame 或共享协议。
use std::{
    cell::UnsafeCell,
    sync::atomic::{AtomicPtr, AtomicU32},
};

/// 生命周期限于一次原生调用，地址保存在 Frame.control。cache/current 的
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
    /// 分派器的保存区。A64 生成码运行时硬件 SP 指向 guest 栈，分派器不能
    /// 在 SP 下方暂存宿主值。
    pub scratch: UnsafeCell<[u64; 13]>,
    pub slots: *mut (),
    /// 仅在运行时持有全执行者排他许可的单指令调用中为1。
    pub atomic_exclusive: u64,
}

impl NativeControl {
    pub const PENDING: usize = core::mem::offset_of!(Self, pending);
    pub const DISPATCH: usize = core::mem::offset_of!(Self, dispatch);
    pub const ATOMIC_EXCLUSIVE: u32 = core::mem::offset_of!(Self, atomic_exclusive) as u32;
}

// 这些偏移只由实际原生执行端消费，纯后端平台仍共用上面完整的 ABI 布局。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
impl NativeControl {
    pub const MESSAGE: usize = core::mem::offset_of!(Self, message);
    pub const CACHE: usize = core::mem::offset_of!(Self, cache);
    pub const SLOTS: usize = core::mem::offset_of!(Self, slots);
    pub const CURRENT: usize = core::mem::offset_of!(Self, current);
    pub const SEEN: usize = core::mem::offset_of!(Self, seen);
    pub const STAMPS: usize = core::mem::offset_of!(Self, stamps);
    pub const SESSION: usize = core::mem::offset_of!(Self, session);
    pub const SCRATCH: usize = core::mem::offset_of!(Self, scratch);
}

// The dispatcher stores q0/q1 at SCRATCH+48 with STP Q, a 16-byte scaled offset.
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
const _: () = assert!(NativeControl::SCRATCH.is_multiple_of(16));
