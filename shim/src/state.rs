//! 共享后端的寄存器帧；这是独立执行器的状态，不冒充 Box64 的完整 x64emu。
#![forbid(unsafe_code)]

mod control;

pub(crate) use control::NativeControl;

use crate::source::Isa;

#[repr(C, align(16))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub gpr: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    /// A64 承载完整 guest PSTATE，按 Target 同步 NZCV 与可选 DIT；
    /// 其余位保留为 guest 状态，不表示已实现对应执行效果。x64 为 RFLAGS。
    pub flags: u64,
    pub tls: [u64; 4],
    /// x64 延迟标志位的操作数/结果/类型；冷边界才计算 RFLAGS。
    pub deferred: [u64; 4],
    pub q: [[u8; 16]; 32],
    pub fpcr: u64,
    pub fpsr: u64,
    pub(crate) window_base: u64,
    pub(crate) exit: u64,
    pub(crate) host_sp: u64,
    pub(crate) entry: u64,
    pub(crate) isa: u64,
    /// 本次原生调用的 NativeControl，入场写入、返回 Rust 后清零。A64 生成码
    /// 运行时硬件 SP 是 guest 栈，只能经 x28 找到它。
    pub(crate) control: u64,
}

impl Frame {
    pub const NZCV_MASK: u64 = 0xf000_0000;
    pub const DIT_MASK: u64 = 1 << 24;

    pub fn new(isa: Isa) -> Self {
        Self {
            gpr: [0; 31],
            sp: 0,
            pc: 0,
            flags: if isa == Isa::X64 { 2 } else { 0 },
            tls: [0; 4],
            q: [[0; 16]; 32],
            fpcr: 0,
            fpsr: 0,
            deferred: [0; 4],
            window_base: 0,
            exit: 0,
            host_sp: 0,
            entry: 0,
            isa: if isa == Isa::A64 { 0 } else { 1 },
            control: 0,
        }
    }

    pub fn isa(&self) -> Isa {
        if self.isa == 0 { Isa::A64 } else { Isa::X64 }
    }

    /// 软件整数完成只合并计算出的 NZCV，保留已恢复的 DIT 和其他 guest 状态。
    pub(crate) fn merge_nzcv(&mut self, value: u64) {
        self.merge_a64_pstate(value, Self::NZCV_MASK);
    }

    /// mask 取自 Target 的托管条件；软件整数完成只用 merge_nzcv。
    pub(crate) fn merge_a64_pstate(&mut self, value: u64, mask: u64) {
        self.flags = (self.flags & !mask) | (value & mask);
    }

    pub const fn register_offset(index: u8) -> u32 {
        core::mem::offset_of!(Self, gpr) as u32 + index as u32 * 8
    }
    pub const SP: u32 = core::mem::offset_of!(Self, sp) as u32;
    pub const PC: u32 = core::mem::offset_of!(Self, pc) as u32;
    pub const FLAGS: u32 = core::mem::offset_of!(Self, flags) as u32;
    pub const TLS: u32 = core::mem::offset_of!(Self, tls) as u32;
    pub const Q: u32 = core::mem::offset_of!(Self, q) as u32;
    pub const FPCR: u32 = core::mem::offset_of!(Self, fpcr) as u32;
    pub const FPSR: u32 = core::mem::offset_of!(Self, fpsr) as u32;
    pub const DEFERRED: u32 = core::mem::offset_of!(Self, deferred) as u32;
    pub const WINDOW_BASE: u32 = core::mem::offset_of!(Self, window_base) as u32;
    pub const EXIT: u32 = core::mem::offset_of!(Self, exit) as u32;
    pub const HOST_SP: u32 = core::mem::offset_of!(Self, host_sp) as u32;
    pub const ENTRY: u32 = core::mem::offset_of!(Self, entry) as u32;
    pub const ISA: u32 = core::mem::offset_of!(Self, isa) as u32;
    pub const CONTROL: u32 = core::mem::offset_of!(Self, control) as u32;

    /// 与生成代码相同的延迟操作编号。只在退出或完整状态观察时物化。
    pub fn materialize_flags(&mut self) -> Result<(), InvalidFlags> {
        let [left, right, result, tag] = self.deferred;
        if tag == 0 {
            return Ok(());
        }
        if !matches!(tag,1..=5 | 9..=13) {
            return Err(InvalidFlags);
        }
        let bits = if tag & 8 == 0 { 32 } else { 64 };
        let mask = if bits == 64 {
            u64::MAX
        } else {
            u64::from(u32::MAX)
        };
        let sign = 1u64 << (bits - 1);
        let (a, b, r) = (left & mask, right & mask, result & mask);
        let (carry, overflow, auxiliary) = match tag & 7 {
            1 => (
                (u128::from(a) + u128::from(b)) > u128::from(mask),
                (!(a ^ b) & (a ^ r) & sign) != 0,
                (a ^ b ^ r) & 16 != 0,
            ),
            2 => (
                a < b,
                ((a ^ b) & (a ^ r) & sign) != 0,
                (a ^ b ^ r) & 16 != 0,
            ),
            3..=5 => (false, false, false),
            _ => unreachable!("validated deferred flag tag"),
        };
        let flags = u64::from(carry)
            | (u64::from((r as u8).count_ones().is_multiple_of(2)) << 2)
            | (u64::from(auxiliary) << 4)
            | (u64::from(r == 0) << 6)
            | (u64::from(r & sign != 0) << 7)
            | (u64::from(overflow) << 11);
        self.flags = (self.flags & !0x8d5) | flags;
        self.deferred = [0; 4];
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("非法的延迟标志位记录")]
pub struct InvalidFlags;
