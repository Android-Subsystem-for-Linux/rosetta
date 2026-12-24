//! x86/x64 CPUID 特性模型与运行时叶查询。
use super::HelperContext;
use crate::{source::Isa, state::Frame};

const BASIC_ECX: u32 =
    (1 << 0) | (1 << 9) | (1 << 13) | (1 << 19) | (1 << 20) | (1 << 22) | (1 << 23);
const BASIC_EDX: u32 = (1 << 0)
    | (1 << 1)
    | (1 << 2)
    | (1 << 3)
    | (1 << 4)
    | (1 << 5)
    | (1 << 6)
    | (1 << 7)
    | (1 << 8)
    | (1 << 11)
    | (1 << 12)
    | (1 << 13)
    | (1 << 14)
    | (1 << 15)
    | (1 << 16)
    | (1 << 17)
    | (1 << 19)
    | (1 << 21)
    | (1 << 23)
    | (1 << 24)
    | (1 << 25)
    | (1 << 26);
const EXTENDED_ECX: u32 = (1 << 0) | (1 << 5) | (1 << 8);
const EXTENDED_EDX: u32 =
    (1 << 0) | (1 << 8) | (1 << 11) | (1 << 15) | (1 << 20) | (1 << 23) | (1 << 24) | (1 << 29);

pub(crate) const fn query_for(isa: Isa, leaf: u32) -> [u32; 4] {
    let x86 = matches!(isa, Isa::X86);
    match leaf {
        0 => [1, 0x756e_6547, 0x6c65_746e, 0x4965_6e69],
        // 32 位模式不支持 SYSENTER/SYSEXIT：清除 SEP（bit 11）。
        1 => [
            0x0004_0651,
            8 << 8,
            BASIC_ECX,
            if x86 {
                BASIC_EDX & !(1 << 11)
            } else {
                BASIC_EDX
            },
        ],
        0x8000_0000 => [0x8000_0008, 0, 0, 0],
        0x8000_0001 => [
            0,
            0,
            EXTENDED_ECX,
            if x86 {
                EXTENDED_EDX & !((1 << 11) | (1 << 29))
            } else {
                EXTENDED_EDX
            },
        ],
        0x8000_0007 => [0, 0, 0, 1 << 8],
        0x8000_0008 => [if x86 { 32 | (32 << 8) } else { 48 | (48 << 8) }, 0, 0, 0],
        _ => [0; 4],
    }
}

pub(super) extern "C" fn helper_cpuid(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let [eax, ebx, ecx, edx] = query_for(frame.isa(), ctx.gpr[0] as u32);
    ctx.gpr[0] = u64::from(eax);
    ctx.gpr[3] = u64::from(ebx);
    ctx.gpr[1] = u64::from(ecx);
    ctx.gpr[2] = u64::from(edx);
    0
}
