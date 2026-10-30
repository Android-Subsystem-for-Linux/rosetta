// x64rt 与 shim 的暂定 guest 控制 ABI；只描述真实切换现场，不是稳定兼容承诺。
// 两侧由同一构建发布；改动时直接更新全部调用方，不保留旧布局。
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

pub const X64RT_MAGIC: u64 = 0x5254_5458_3634_5254;
pub const X64RT_VERSION: u64 = 7;
pub const X64_SIGNAL_COUNT: usize = 64;
pub const X64_SS_ONSTACK: u32 = 1;
pub const X64_SS_DISABLE: u32 = 2;
pub const X64RT_ENTER_HLT: u16 = 0x724;
pub const X64RT_RESUME_HLT: u16 = 0x725;
pub const X64RT_RAX: usize = 0;
pub const X64RT_RSP: usize = 4;
pub const X64RT_RDI: usize = 7;
pub const X64RT_RSI: usize = 6;
pub const X64RT_RDX: usize = 2;
pub const X64RT_ACTIVE_A64: u64 = 0;
pub const X64RT_ACTIVE_X64: u64 = 1;

#[derive(Clone, Debug, Default, FromBytes, Immutable, IntoBytes, KnownLayout)]
#[repr(C)]
pub struct A64State {
    pub gpr: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub flags: u64,
    pub tls: [u64; 4],
    pub q: [[u8; 16]; 32],
    pub fpcr: u64,
    pub fpsr: u64,
}

#[derive(Clone, Debug, Default, FromBytes, Immutable, IntoBytes, KnownLayout)]
#[repr(C)]
pub struct X64State {
    pub gpr: [u64; 16],
    pub pc: u64,
    pub flags: u64,
    pub tls: [u64; 4],
    pub deferred: [u64; 4],
    /// XMM0–15 与 YMM0–15 的高 128 位。
    pub q: [[u8; 16]; 32],
    pub fpcr: u64,
    pub fpsr: u64,
    pub x87_status: u64,
    pub x87_selectors: u64,
    pub x87_ip: u64,
    pub x87_dp: u64,
    pub mxcsr: u64,
    pub x87: [[u8; 16]; 8],
    /// 使包含该状态的16字节对齐控制块没有隐式尾部填充。
    pub padding: [u64; 3],
}

#[derive(Clone, Copy, Debug, Default, FromBytes, Immutable, IntoBytes, KnownLayout)]
#[repr(C)]
pub struct X64SignalAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

#[derive(Clone, Copy, Debug, FromBytes, Immutable, IntoBytes, KnownLayout)]
#[repr(C)]
pub struct X64SignalStack {
    pub sp: u64,
    pub flags: u32,
    pub padding: u32,
    pub size: u64,
}

impl Default for X64SignalStack {
    fn default() -> Self {
        Self {
            sp: 0,
            flags: X64_SS_DISABLE,
            padding: 0,
            size: 0,
        }
    }
}

impl X64SignalStack {
    pub fn top(&self) -> u64 {
        self.sp.wrapping_add(self.size)
    }

    pub fn contains(&self, address: u64) -> bool {
        self.flags & X64_SS_DISABLE == 0 && self.sp < address && address <= self.top()
    }
}

#[derive(Clone, Debug, FromBytes, Immutable, IntoBytes, KnownLayout)]
#[repr(C)]
pub struct X64Fault {
    pub info: [u8; 128],
    pub trap_number: u64,
    pub error_code: u64,
    pub pending: u64,
    pub oldmask: u64,
}

impl Default for X64Fault {
    fn default() -> Self {
        Self {
            info: [0; 128],
            trap_number: 0,
            error_code: 0,
            pending: 0,
            oldmask: 0,
        }
    }
}

#[derive(Clone, Debug, FromBytes, Immutable, IntoBytes, KnownLayout)]
#[repr(C, align(16))]
pub struct X64rtControl {
    pub magic: u64,
    pub version: u64,
    pub syscall_gate: u64,
    pub fault_gate: u64,
    pub control_size: u64,
    pub active: u64,
    pub syscall_active: u64,
    pub a64: A64State,
    pub x64: X64State,
    pub fault: X64Fault,
    pub signal_stack: X64SignalStack,
}

impl X64rtControl {
    pub fn new(syscall_gate: u64, fault_gate: u64) -> Self {
        let x64 = X64State {
            x87_status: 0x037f | (0xffff_u64 << 32),
            mxcsr: 0x1f80,
            ..X64State::default()
        };
        Self {
            magic: X64RT_MAGIC,
            version: X64RT_VERSION,
            syscall_gate,
            fault_gate,
            control_size: size_of::<Self>() as u64,
            active: X64RT_ACTIVE_A64,
            syscall_active: 0,
            a64: A64State::default(),
            x64,
            fault: X64Fault::default(),
            signal_stack: X64SignalStack::default(),
        }
    }
}

const _: () = assert!(size_of::<X64rtControl>().is_multiple_of(16));
