// x64rt 与 shim 的 ISA gate 契约，只在此定义；x64rt 的 C 头文件由
// shim/tools/x64rt-bindings 经 cbindgen 生成。两侧同一构建发布，不保留旧布局。
//
// x64rt 以 x0 = x64emu_t 的 guest 地址执行 A64 `HLT #X64RT_ENTER_HLT`。shim 从
// x64emu_t 装入 x64 现场并执行；遇到下列事件时把精确现场写回 x64emu_t，从 HLT
// 的下一条 A64 指令返回 X64rtEvent（x0 = exit，x1 = detail）。返回后只有 SP、
// TPIDR 和 PSTATE 保持进入前的值，其余 A64 寄存器由调用方保存。

/// A64 HLT 的保留立即数；Sentry 与原生执行都不使用这个编码。
pub const X64RT_ENTER_HLT: u16 = 0x724;

/// 返回 x64rt 的原因；RIP 的位置与 Box64 解释器处理同一事件时一致。
#[repr(u64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum X64rtExit {
    /// 内存故障或异步中断已交给 Sentry 处理；x64rt 直接重新进入。
    Retry = 0,
    /// SYSCALL；RIP 指向下一条指令。
    Syscall = 1,
    /// INT3；RIP 指向 0xCC 之后，与 Box64 的 bridge 签名约定一致。
    Breakpoint = 2,
    /// INT n（n 不为 3）；RIP 指向本指令，detail 低 8 位为向量、8..15 位为指令长度。
    Interrupt = 3,
    /// #GP(0)：非 canonical 地址或特权操作；RIP 指向本指令。
    GeneralProtection = 4,
    /// #SS：隐含栈访问越过 canonical 范围；RIP 指向本指令。
    StackFault = 5,
    /// #DE：除零或商溢出；RIP 指向本指令。
    DivideError = 6,
    /// 未屏蔽的 x87/SSE 浮点异常；detail 为 Linux 的 FPE_* si_code。
    FloatingPoint = 7,
    /// shim 尚未实现的合法 x64 指令；RIP 指向本指令。
    Unsupported = 8,
}

/// x64rt gate 的返回值，按 AAPCS64 由 x0/x1 返回。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct X64rtEvent {
    pub exit: X64rtExit,
    pub detail: u64,
}
