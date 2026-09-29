//! 原生寄存器访问的安全封装(生产 asm! 的唯一出口)。
//! 这些指令都不触碰内存;调用者无须 unsafe。
//! SAFETY 契约:仅限 aarch64-android;调用线程必须未被屏蔽对应寄存器。

/// 读 FPSR(浮点状态寄存器)。
#[inline(always)]
pub(crate) fn read_fpsr() -> u64 {
    let value: u64;
    // SAFETY: mrs 只读本线程寄存器,无内存副作用。
    unsafe { core::arch::asm!("mrs {value}, fpsr", value = out(reg) value, options(nomem, nostack)) };
    value
}

/// 写 FPSR。
#[inline(always)]
pub(crate) fn write_fpsr(value: u64) {
    // SAFETY: msr 只写本线程寄存器。
    unsafe { core::arch::asm!("msr fpsr, {value}", value = in(reg) value, options(nomem, nostack)) };
}

/// 读 FPCR(浮点控制寄存器)。
#[inline(always)]
pub(crate) fn read_fpcr() -> u64 {
    let value: u64;
    // SAFETY: 同 read_fpsr。
    unsafe { core::arch::asm!("mrs {value}, fpcr", value = out(reg) value, options(nomem, nostack)) };
    value
}

/// 写 FPCR。
#[inline(always)]
pub(crate) fn write_fpcr(value: u64) {
    // SAFETY: 同 write_fpsr。
    unsafe { core::arch::asm!("msr fpcr, {value}", value = in(reg) value, options(nomem, nostack)) };
}

/// 读 x18(宿主侧 TLS 指针;入口/故障切换前保存)。
#[inline(always)]
pub(crate) fn read_x18() -> u64 {
    let value: u64;
    // SAFETY: mov 只读寄存器。
    unsafe { core::arch::asm!("mov {value}, x18", value = out(reg) value, options(nomem, nostack)) };
    value
}

/// 读 cntvct_el0(虚拟计数器;故障路径计时)。
#[inline(always)]
pub(crate) fn cntvct() -> u64 {
    let value: u64;
    // SAFETY: mrs 只读。
    unsafe { core::arch::asm!("mrs {value}, cntvct_el0", value = out(reg) value, options(nomem, nostack)) };
    value
}
