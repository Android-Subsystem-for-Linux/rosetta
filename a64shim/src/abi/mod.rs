//! 引擎边界现场与上游协议身份。内存访问实现集中在 shm。
#![deny(unsafe_code)]

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};
pub mod branch_cache;
pub mod engine;
#[allow(unsafe_code)]
#[cfg(target_os = "android")]
pub mod shm;

/// 汇编、故障回译和线程迁移共用的逻辑客体现场。
#[repr(C, align(16))]
#[derive(Clone, Debug, FromBytes, IntoBytes, KnownLayout, Immutable, Default)]
pub struct GuestImage {
    pub regs: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
    pub fpsr: u32,
    pub fpcr: u32,
    pub reserved: u64,
    pub vectors: [[u8; 16]; 32],
    pub tpidr: u64,
    pub padding: [u8; 8],
}

impl GuestImage {
    /// 只合并执行线程实际支持的客体状态,保留宿主缓解/模式位边界。
    pub fn fault_pstate(guest_pstate: u64, host_pstate: u64, dit_supported: bool) -> u64 {
        const NZCV: u64 = 0xf000_0000;
        const DIT: u64 = 1 << 24;
        let mask = NZCV | if dit_supported { DIT } else { 0 };
        (guest_pstate & !mask) | (host_pstate & mask)
    }

    /// syscall 同上下文续跑只允许返回值 x0 变化。逐字段精确比较,
    /// 不使用会发生抵消的异或摘要,也不省略 FPSR/FPCR 或虚拟 TLS。
    pub fn can_resume_same(&self, next: &Self) -> bool {
        self.regs[1..] == next.regs[1..]
            && self.sp == next.sp
            && self.pc == next.pc
            && self.pstate == next.pstate
            && self.fpsr == next.fpsr
            && self.fpcr == next.fpcr
            && self.vectors == next.vectors
            && self.tpidr == next.tpidr
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    #[test]
    fn host_mitigation_bits_do_not_replace_guest_pstate() {
        assert_eq!(
            GuestImage::fault_pstate(0xa000_0000, 0x6000_1000, false),
            0x6000_0000
        );
        assert_eq!(
            GuestImage::fault_pstate(0xa100_0000, 0x6000_1000, false),
            0x6100_0000
        );
    }

    #[test]
    fn supported_dit_uses_the_fault_value_without_importing_host_mitigations() {
        for (guest, host, expected) in [
            (0xa100_0000, 0x6000_1000, 0x6000_0000),
            (0xa000_0000, 0x6100_1000, 0x6100_0000),
            (0xa000_1000, 0x6100_0000, 0x6100_1000),
        ] {
            assert_eq!(GuestImage::fault_pstate(guest, host, true), expected);
        }
        assert_eq!(
            GuestImage::fault_pstate(0xa000_0000, 0x6100_1000, false),
            0x6000_0000
        );
    }

    #[test]
    fn only_the_syscall_return_value_may_change() {
        let image = GuestImage::default();
        let mut next = image.clone();
        next.regs[0] = 123;
        assert!(image.can_resume_same(&next));
        for reg in 1..31 {
            let mut changed = next.clone();
            changed.regs[reg] = 1;
            assert!(!image.can_resume_same(&changed));
        }
    }

    #[test]
    fn equal_xor_deltas_do_not_cancel_out() {
        let image = GuestImage::default();
        let mut next = image.clone();
        next.regs[4] ^= 7;
        next.regs[5] ^= 7;
        assert!(!image.can_resume_same(&next));
        next = image.clone();
        next.vectors[3][5] ^= 0x40;
        next.vectors[7][5] ^= 0x40;
        assert!(!image.can_resume_same(&next));
    }

    #[test]
    fn floating_point_control_tls_and_pstate_are_architectural_state() {
        let image = GuestImage::default();
        for mutate in [
            |next: &mut GuestImage| next.fpsr = 1,
            |next: &mut GuestImage| next.fpcr = 1 << 22,
            |next: &mut GuestImage| next.tpidr = 0x1234,
            |next: &mut GuestImage| next.pstate = 1 << 24,
            |next: &mut GuestImage| next.sp = 16,
            |next: &mut GuestImage| next.pc = 4,
        ] {
            let mut next = image.clone();
            mutate(&mut next);
            assert!(!image.can_resume_same(&next));
        }
    }
}

pub const REGS_OFFSET: usize = core::mem::offset_of!(GuestImage, regs);
pub const SP_OFFSET: usize = core::mem::offset_of!(GuestImage, sp);
pub const PC_OFFSET: usize = core::mem::offset_of!(GuestImage, pc);
pub const PSTATE_OFFSET: usize = core::mem::offset_of!(GuestImage, pstate);
pub const VECTORS_OFFSET: usize = core::mem::offset_of!(GuestImage, vectors);
pub const TPIDR_OFFSET: usize = core::mem::offset_of!(GuestImage, tpidr);

const _: () = {
    assert!(core::mem::size_of::<GuestImage>() == 816);
    assert!(SP_OFFSET == 248);
    assert!(PC_OFFSET == 256);
    assert!(PSTATE_OFFSET == 264);
    assert!(VECTORS_OFFSET == 288);
    assert!(TPIDR_OFFSET == 800);
};

/// ThreadContext.ThreadID 的值与 Linux tid 分属不同身份空间。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThreadHandle {
    pub sysmsg_id: u32,
    pub native_tid: i32,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContextId(pub u32);

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GuestPc(pub u64);

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HostAddress(pub u64);
