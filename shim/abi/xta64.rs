// xta64 与 shim 的 ISA gate 契约，只在此定义；xta64 的 C 头文件由
// shim/tools/xta64-bindings 经 cbindgen 生成。两侧同一构建发布，不保留旧布局。
//
// xta64 以 x0 = x64emu_t 的 guest 地址执行 A64 `HLT #XTA64_ENTER_HLT`。shim 从
// x64emu_t 装入 x64 现场并执行；遇到下列事件时把精确现场写回 x64emu_t，从 HLT
// 的下一条 A64 指令返回 Xta64Event（x0 = exit，x1 = detail）。返回后只有 SP、
// TPIDR 和 PSTATE 保持进入前的值，其余 A64 寄存器由调用方保存。进入时 x1 是
// Xta64Bridges 的 guest 地址（可为 0），x2 按值承载 Xta64Options。

/// A64 HLT 的保留立即数；Sentry 与原生执行都不使用这个编码。
pub const XTA64_ENTER_HLT: u16 = 0x724;

/// bridge 直接调用的 A64 返回点执行 `HLT #XTA64_RETURN_HLT`：shim 从 A64 栈上的
/// 保存记录恢复调用前的 x64 现场，RAX/RDX 取 A64 x0/x1，从 bridge 的 RET 继续。
pub const XTA64_RETURN_HLT: u16 = 0x725;

/// [`Xta64Bridges::wrappers`] 的槽数（2 的幂）与线性探测上限。
pub const XTA64_BRIDGE_SLOTS: usize = 1024;
pub const XTA64_BRIDGE_PROBES: usize = 8;

/// 进入 gate 时 x1 指向的 bridge 登记，由 xta64 写、shim 只读。
///
/// 对 Box64 `isSimpleWrapper` 为 1 的 wrapper，Box64 dynarec 在 bridge 处直接调用目标
/// 函数（`call_n`）；shim 在 INT3 出口做同样的调用，只认这里登记过的 wrapper。槽位
/// 按 `(wrapper >> 2) & (SLOTS - 1)` 起始线性探测，0 为空槽，登记后不删除。
#[repr(C)]
pub struct Xta64Bridges {
    /// 直接调用的 A64 返回地址（LR），该处是 `HLT #XTA64_RETURN_HLT`。
    pub return_address: u64,
    pub wrappers: [u64; XTA64_BRIDGE_SLOTS],
}

/// 进入 gate 时 x2 的值：Box64 已解析（环境变量与 rcfile）的 x64 代码生成选项，含义与
/// Box64 dynarec 读取的同名设置相同。按 AAPCS64，x2 的低 16 位依次是两个字段，其余位未定义。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xta64Options {
    /// `BOX64_DYNAREC_FASTNAN`：0 或 1。
    pub fast_nan: u8,
    /// `BOX64_DYNAREC_FASTROUND`：0、1 或 2。
    pub fast_round: u8,
}

/// 返回 xta64 的原因；RIP 的位置与 Box64 解释器处理同一事件时一致。
#[repr(u64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Xta64Exit {
    /// 内存故障或异步中断已交给 Sentry 处理；xta64 直接重新进入。
    Retry = 0,
    /// SYSCALL；RIP 指向下一条指令。
    Syscall = 1,
    /// INT3；RIP 指向 0xCC 之后，与 Box64 的 bridge 签名约定一致。
    Breakpoint = 2,
    /// INT n（n 不为 3）；RIP 指向本指令，detail 低 8 位为向量、8..15 位为指令长度。
    Interrupt = 3,
    /// #GP(0)：非 canonical 控制目标或常数地址、特权操作；RIP 指向本指令。
    GeneralProtection = 4,
    /// #DE：除零或商溢出；RIP 指向本指令。
    DivideError = 5,
    /// 未屏蔽的 x87/SSE 浮点异常；detail 为 Linux 的 FPE_* si_code。
    FloatingPoint = 6,
    /// shim 尚未实现的合法 x64 指令；RIP 指向本指令。
    Unsupported = 7,
}

/// xta64 gate 的返回值，按 AAPCS64 由 x0/x1 返回。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xta64Event {
    pub exit: Xta64Exit,
    pub detail: u64,
}
