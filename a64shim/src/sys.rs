//! Android arm64 宿主系统调用的单一入口；不经过 C 函数边界。

use core::arch::asm;

#[inline]
pub(crate) fn raw_syscall(sysno: u64, args: [u64; 6]) -> i64 {
    let mut x0 = args[0];
    unsafe {
        asm!("svc #0", in("x8") sysno,
            inlateout("x0") x0,
            in("x1") args[1], in("x2") args[2], in("x3") args[3],
            in("x4") args[4], in("x5") args[5],
            options(nostack));
    }
    x0 as i64
}
