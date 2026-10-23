//! 参考指令由固定真实 .inst 执行，不借用 Compiler 的结果或恢复模型。
use super::*;

pub(super) struct Native;

impl Native {
    pub fn compare(case: Case, expected: u64, desired: u64, address: u64) -> u64 {
        macro_rules! cas {
            ($word:literal) => {{
                let mut result = expected;
                unsafe { core::arch::asm!(
                    ".inst {word}", word = const ($word as u32),
                    inout("x0") result, in("x1") desired, in("x2") address,
                    options(nostack, preserves_flags)
                ); }
                result
            }};
        }
        match (case.size, case.acquire, case.release) {
            (0, false, false) => cas!(0x08a07c41),
            (0, true, false) => cas!(0x08e07c41),
            (0, false, true) => cas!(0x08a0fc41),
            (0, true, true) => cas!(0x08e0fc41),
            (1, false, false) => cas!(0x48a07c41),
            (1, true, false) => cas!(0x48e07c41),
            (1, false, true) => cas!(0x48a0fc41),
            (1, true, true) => cas!(0x48e0fc41),
            (2, false, false) => cas!(0x88a07c41),
            (2, true, false) => cas!(0x88e07c41),
            (2, false, true) => cas!(0x88a0fc41),
            (2, true, true) => cas!(0x88e0fc41),
            (3, false, false) => cas!(0xc8a07c41),
            (3, true, false) => cas!(0xc8e07c41),
            (3, false, true) => cas!(0xc8a0fc41),
            (3, true, true) => cas!(0xc8e0fc41),
            _ => unreachable!("CAS width"),
        }
    }
}
