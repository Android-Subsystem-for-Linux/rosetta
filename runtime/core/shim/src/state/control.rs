//! 编译器与执行端共用的进程内入场 ABI；不属于 guest Frame 或共享协议。
use crate::source::Isa;
use std::sync::atomic::AtomicU32;

/// 生命周期限于一次原生调用，地址保存在 Frame.control。
#[repr(C)]
pub(crate) struct NativeControl {
    pub message: *const AtomicU32,
    /// 仅在运行时持有全执行者排他许可的单指令调用中为1。
    pub atomic_exclusive: u64,
}

impl NativeControl {
    pub const ATOMIC_EXCLUSIVE: u32 = core::mem::offset_of!(Self, atomic_exclusive) as u32;
}

// 这些偏移只由实际原生执行端消费，纯后端平台仍共用上面完整的 ABI 布局。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
impl NativeControl {
    pub const MESSAGE: usize = core::mem::offset_of!(Self, message);
}

/// guest PC 到原生入口的两级跳转表。每种 ISA 一张：根以 PC 的
/// `[ROOT_SHIFT, GUEST_BITS)` 位索引叶，叶以 ISA 的指令粒度索引入口地址；
/// 0 表示未准入。生成码在每个出口内联查表（对应 Box64 的 jump table），
/// 运行时只在 Code 锁内改写，撤销把入口写回 0。
pub(crate) struct JumpLayout;

impl JumpLayout {
    /// guest 地址窗口的位宽上限；更高位非零的目标直接回 Rust 交付故障。
    /// 窗口不能超过它：其上的代码不进跳转表，每次出口都回 Rust 重验。
    pub const GUEST_BITS: u32 = 39;
    pub const ROOT_SHIFT: u32 = 20;
    pub const ROOT_BITS: u32 = Self::GUEST_BITS - Self::ROOT_SHIFT;

    /// A64 指令四字节对齐；x64 入口可在任意字节。
    pub const fn leaf_shift(isa: Isa) -> u32 {
        match isa {
            Isa::A64 => 2,
            Isa::X64 => 0,
        }
    }

    /// 每线程出口查找缓存的项数位宽。每项 16 字节：取反的 guest PC、入口。
    pub const LOOKUP_BITS: u32 = 14;

    /// guest PC 在查找缓存中的项号。
    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(dead_code, reason = "the jump tables live in the native runtime")
    )]
    pub const fn lookup_index(isa: Isa, pc: u64) -> usize {
        ((pc >> Self::leaf_shift(isa)) & ((1 << Self::LOOKUP_BITS) - 1)) as usize
    }

    /// 第 index 项的空值：取反后的 PC 落在另一项，任何 PC 都不会在这一项命中。
    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(dead_code, reason = "the jump tables live in the native runtime")
    )]
    pub const fn lookup_vacant(isa: Isa, index: usize) -> u64 {
        !(((index ^ 1) as u64) << Self::leaf_shift(isa))
    }

    pub const fn leaf_bits(isa: Isa) -> u32 {
        Self::ROOT_SHIFT - Self::leaf_shift(isa)
    }

    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(dead_code, reason = "the jump tables live in the native runtime")
    )]
    pub const fn root_index(pc: u64) -> usize {
        ((pc >> Self::ROOT_SHIFT) & ((1 << Self::ROOT_BITS) - 1)) as usize
    }

    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(dead_code, reason = "the jump tables live in the native runtime")
    )]
    pub const fn leaf_index(isa: Isa, pc: u64) -> usize {
        ((pc >> Self::leaf_shift(isa)) & ((1 << Self::leaf_bits(isa)) - 1)) as usize
    }
}
