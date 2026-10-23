//! 原生 oracle 从独立字面操作码发射，只用原始 ABI 入口，不依赖 Compiler。
use super::*;

#[repr(C)]
pub(super) struct Observation {
    pub result: u64,
    pub source: u64,
    pub address: u64,
    pub flags: u64,
}
pub(super) struct Native;
core::arch::global_asm!(
    ".text",
    ".global shim_rmw_native_enter",
    ".hidden shim_rmw_native_enter",
    "shim_rmw_native_enter:",
    "stp x19,x30,[sp,#-16]!",
    "mov x19,x0",
    "mov x16,x1",
    "ldp x0,x1,[x19]",
    "ldp x2,x3,[x19,#16]",
    "msr nzcv,x3",
    "blr x16",
    "str x0,[x19]",
    "mrs x3,nzcv",
    "str x3,[x19,#24]",
    "ldp x19,x30,[sp],#16",
    "ret",
);
impl Native {
    pub unsafe fn prepare(pointer: u64, page: usize, case: Case) -> *const u8 {
        let operation = match case.kind {
            Rmw::Add => 0x3820_0000,
            Rmw::Clear => 0x3820_1000,
            Rmw::Xor => 0x3820_2000,
            Rmw::Set => 0x3820_3000,
            Rmw::SignedMax => 0x3820_4000,
            Rmw::SignedMin => 0x3820_5000,
            Rmw::UnsignedMax => 0x3820_6000,
            Rmw::UnsignedMin => 0x3820_7000,
            Rmw::Swap => 0x3820_8000,
        };
        let rs = if case.source == 31 {
            31
        } else if case.source == case.destination {
            0
        } else {
            1
        };
        let rt = if case.destination == 31 { 31 } else { 0 };
        let word = operation
            | (case.size << 30)
            | (u32::from(case.acquire) << 23)
            | (u32::from(case.release) << 22)
            | (rs << 16)
            | (2 << 5)
            | rt;
        assert_eq!(
            unsafe {
                libc::mprotect(
                    pointer as *mut libc::c_void,
                    page,
                    libc::PROT_READ | libc::PROT_WRITE,
                )
            },
            0
        );
        unsafe {
            (pointer as *mut u32).write(word);
            ((pointer + 4) as *mut u32).write(0xd65f_03c0);
            asm::publish(pointer as *mut u8, pointer as *mut u8, 8);
        }
        assert_eq!(
            unsafe {
                libc::mprotect(
                    pointer as *mut libc::c_void,
                    page,
                    libc::PROT_READ | libc::PROT_EXEC,
                )
            },
            0
        );
        pointer as *const u8
    }
    pub unsafe fn enter(state: &mut Observation, code: *const u8) {
        unsafe extern "C" {
            fn shim_rmw_native_enter(state: *mut Observation, code: *const u8);
        }
        unsafe { shim_rmw_native_enter(state, code) };
    }
}
