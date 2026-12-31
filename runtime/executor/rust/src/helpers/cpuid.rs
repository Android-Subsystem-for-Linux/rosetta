//! x86/x64 CPUID 特性模型与运行时叶查询（经 `w23` 透传 Target 能力位图）。
use super::HelperContext;
use crate::{source::Isa, state::Frame};

/// `Target` 经 `w23` 透传给 CPUID Helper 的能力位图。
pub(crate) const CAPS_AVX: u32 = 1 << 0;
pub(crate) const CAPS_AES: u32 = 1 << 1;
pub(crate) const CAPS_PMULL: u32 = 1 << 2;
pub(crate) const CAPS_AVX2: u32 = 1 << 3;

const BASIC_ECX: u32 =
    (1 << 0) | (1 << 9) | (1 << 13) | (1 << 19) | (1 << 20) | (1 << 22) | (1 << 23);
const AVX_ECX: u32 = (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29);
const AVX2_ECX: u32 = 1 << 12;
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
const LEAF7_BASE_EBX: u32 = (1 << 3) | (1 << 8) | (1 << 23) | (1 << 29);
const EXTENDED_ECX: u32 = (1 << 0) | (1 << 5) | (1 << 8);
const EXTENDED_EDX: u32 = (1 << 0)
    | (1 << 8)
    | (1 << 11)
    | (1 << 15)
    | (1 << 20)
    | (1 << 23)
    | (1 << 24)
    | (1 << 27)
    | (1 << 29);

pub(crate) const fn query_for(isa: Isa, leaf: u32, subleaf: u32, caps: u32) -> [u32; 4] {
    let x86 = matches!(isa, Isa::X86);
    let avx = caps & CAPS_AVX != 0;
    let avx2 = avx && (caps & CAPS_AVX2 != 0);
    let aes = caps & CAPS_AES != 0;
    let pmull = caps & CAPS_PMULL != 0;
    match leaf {
        0 => [
            if avx { 0x0d } else { 7 },
            0x756e_6547,
            0x6c65_746e,
            0x4965_6e69,
        ],
        // 32 位模式不支持 SYSENTER/SYSEXIT：清除 SEP（bit 11）。
        1 => {
            let ecx = BASIC_ECX
                | if pmull { 1 << 1 } else { 0 }
                | if aes { 1 << 25 } else { 0 }
                | if avx { AVX_ECX } else { 0 }
                | if avx2 { AVX2_ECX } else { 0 };
            let edx = if x86 {
                BASIC_EDX & !(1 << 11)
            } else {
                BASIC_EDX
            };
            [0x0004_0651, 8 << 8, ecx, edx]
        }
        7 if subleaf == 0 => {
            let ebx = LEAF7_BASE_EBX | if avx2 { 1 << 5 } else { 0 };
            [0, ebx, 0, 0]
        }
        0x0d if avx => match subleaf {
            0 => [7, 832, 832, 0],
            1 => [1, 0, 0, 0],
            2 => [256, 576, 0, 0],
            _ => [0; 4],
        },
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
    let [eax, ebx, ecx, edx] = query_for(
        frame.isa(),
        ctx.gpr[0] as u32,
        ctx.gpr[1] as u32,
        ctx.scratch[0] as u32,
    );
    ctx.gpr[0] = u64::from(eax);
    ctx.gpr[3] = u64::from(ebx);
    ctx.gpr[1] = u64::from(ecx);
    ctx.gpr[2] = u64::from(edx);
    0
}
