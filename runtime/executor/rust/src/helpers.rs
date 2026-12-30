//! 冷路径纯计算 Rust Helper 派发表与调用上下文；零 guest 访存、零分配、零 unwind。
#![forbid(unsafe_code)]

pub(crate) mod cpuid;
pub(crate) mod crc32;
pub(crate) mod divide;
pub(crate) mod f16c;
pub(crate) mod fma;
pub(crate) mod hash;
pub(crate) mod permute;
pub(crate) mod string_compare;
pub(crate) mod x86;
pub(crate) mod x87;
mod x87_arith;
pub(crate) mod x87_convert;
pub(crate) mod x87_transcendental;

use crate::state::Frame;

/// 汇编跳板在宿主栈上保存的 x64 寄存器现场与冷调用参数/返回槽。
#[repr(C, align(16))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HelperContext {
    /// guest x64 通用寄存器 x0..x15（RAX..R15）。
    pub gpr: [u64; 16],
    /// guest x64 延迟标志寄存器 x19..x22。
    pub deferred: [u64; 4],
    /// 跳板暂存参数与返回值槽 x23..x26（入口时 `scratch[3]` 低 32 位为 `HelperId`）。
    pub scratch: [u64; 4],
    /// guest x64 XMM0..XMM15（`q[0..16]`）以及从 guest 内存载入的 128 位操作数槽 `q[16]`（q16）。
    pub q: [[u8; 16]; 17],
}

/// 冷路径 Helper 派发表索引；JIT 仅编码立即数编号，经 `Frame.helpers` 间接寻址以保持 SHC3 位置无关。
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HelperId {
    Cpuid = 0,
    Permute = 1,
    Divide128Unsigned = 2,
    Divide128Signed = 3,
    Hash = 4,
    StringCompare = 5,
    X87Load = 6,
    X87Store = 7,
    X87StoreInteger = 8,
    X87Sign = 9,
    X87Exchange = 10,
    X87Compare = 11,
    X87Binary = 12,
    X87Sqrt = 13,
    X87RoundIntegral = 14,
    X86Flags = 15,
    X86Bcd = 16,
    X87Misc = 17,
    X87Transcendental = 18,
    Crc32 = 19,
    F16Convert = 20,
    Fma = 21,
}

/// 统一 `extern "C"` Helper 签名：返回值为跳板对 `Arena` 返回 PC（`x16`）施加的字节偏移（0 或 8）。
pub(crate) type HelperFn = extern "C" fn(&mut Frame, &mut HelperContext) -> u64;

#[cfg_attr(
    not(all(
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    )),
    expect(
        dead_code,
        reason = "HELPER_TABLE 仅由原生 A64 Linux/Android 跳板经 Frame.helpers[1] 派发，宿主测试直接调用各函数"
    )
)]
pub(crate) static HELPER_TABLE: [HelperFn; 22] = [
    cpuid::helper_cpuid,
    permute::helper_permute,
    divide::helper_divide128_unsigned,
    divide::helper_divide128_signed,
    hash::helper_hash,
    string_compare::helper_string_compare,
    x87::helper_x87_load,
    x87::helper_x87_store,
    x87::helper_x87_store_integer,
    x87::helper_x87_sign,
    x87::helper_x87_exchange,
    x87::helper_x87_compare,
    x87::helper_x87_binary,
    x87::helper_x87_sqrt,
    x87::helper_x87_round_integral,
    x86::helper_x86_flags,
    x86::helper_x86_bcd,
    x87::helper_x87_misc,
    x87_transcendental::helper_x87_transcendental,
    crc32::helper_crc32,
    f16c::helper_f16c,
    fma::helper_fma,
];

const _: () = {
    assert!(core::mem::size_of::<HelperContext>() == 464);
    assert!(core::mem::align_of::<HelperContext>() == 16);
    assert!(core::mem::offset_of!(HelperContext, gpr) == 0);
    assert!(core::mem::offset_of!(HelperContext, deferred) == 128);
    assert!(core::mem::offset_of!(HelperContext, scratch) == 160);
    assert!(core::mem::offset_of!(HelperContext, q) == 192);
};

#[cfg(test)]
mod tests;
