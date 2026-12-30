//! 纯静态宿主机 `InstCount` 编译体积回归守卫：无需 QEMU，直接统计热点 x64/x86 指令的
//! A64 发射条数（`artifact.code().len() / 4`），防止代码生成膨胀静默回归。
#![forbid(unsafe_code)]

use shim::{
    backend::Compiler,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth, X64FastRound},
};

struct BudgetCase {
    name: &'static str,
    isa: Isa,
    bytes: &'static [u8],
    native_max: usize,
    precise_max: usize,
}

fn compile_inst_count(isa: Isa, bytes: &[u8], target: Target) -> usize {
    let source = Source::new(isa, 0x1_0000, bytes).expect("valid source");
    let artifact = Compiler::compile(source, target)
        .unwrap_or_else(|err| panic!("failed to compile {bytes:02x?}: {err}"));
    assert_eq!(
        artifact.code().len() % 4,
        0,
        "A64 emitted code length must be 4-byte aligned"
    );
    artifact.code().len() / 4
}

fn x64_target(precise: bool) -> Target {
    let native = A64Features::new(false, true)
        .with_crypto(true, true)
        .with_crc(true);
    let guest = A64Features::new(false, false);
    let base = Target::new(native, guest)
        .expect("valid target")
        .with_x64_address_width(X64AddressWidth::Bits48);
    if precise {
        base.with_x64_fast_nan(false)
            .with_x64_fast_round(X64FastRound::Precise)
    } else {
        base
    }
}

/// 热点 x64/x86 序列编译体积上限（含统一入口/出口桩开销；按实测基线加约 18–25% 裕度，发现膨胀立即失败）。
const HOT_CASES: &[BudgetCase] = &[
    // Integer ALU
    BudgetCase {
        name: "add_r64_r64",
        isa: Isa::X64,
        bytes: &[0x48, 0x01, 0xd8], // add rax, rbx (actual: 18/18)
        native_max: 22,
        precise_max: 22,
    },
    BudgetCase {
        name: "xor_r32_r32",
        isa: Isa::X64,
        bytes: &[0x31, 0xc0], // xor eax, eax (actual: 17/17)
        native_max: 21,
        precise_max: 21,
    },
    BudgetCase {
        name: "imul_r64_r64",
        isa: Isa::X64,
        bytes: &[0x48, 0x0f, 0xaf, 0xc3], // imul rax, rbx (actual: 22/22)
        native_max: 28,
        precise_max: 28,
    },
    BudgetCase {
        name: "lea_sib_disp32",
        isa: Isa::X64,
        bytes: &[0x48, 0x8d, 0x84, 0xf7, 0x10, 0x00, 0x00, 0x00], // lea rax, [rdi + rsi*8 + 0x10] (actual: 15/15)
        native_max: 20,
        precise_max: 20,
    },
    // Memory & Stack
    BudgetCase {
        name: "mov_load_r64_disp8",
        isa: Isa::X64,
        bytes: &[0x48, 0x8b, 0x47, 0x10], // mov rax, [rdi + 0x10] (actual: 15/15)
        native_max: 20,
        precise_max: 20,
    },
    BudgetCase {
        name: "mov_store_r64_disp8",
        isa: Isa::X64,
        bytes: &[0x48, 0x89, 0x47, 0x10], // mov [rdi + 0x10], rax (actual: 15/15)
        native_max: 20,
        precise_max: 20,
    },
    BudgetCase {
        name: "push_pop_r64",
        isa: Isa::X64,
        bytes: &[0x53, 0x5b], // push rbx; pop rbx (actual: 17/17)
        native_max: 22,
        precise_max: 22,
    },
    // Control flow
    BudgetCase {
        name: "cmp_jne_short",
        isa: Isa::X64,
        bytes: &[0x48, 0x39, 0xd8, 0x75, 0x00], // cmp rax, rbx; jne +0 (actual: 26/26)
        native_max: 32,
        precise_max: 32,
    },
    BudgetCase {
        name: "ret_x64",
        isa: Isa::X64,
        bytes: &[0xc3], // ret (actual: 64/64，含跳转表快查桩)
        native_max: 76,
        precise_max: 76,
    },
    // Atomics
    BudgetCase {
        name: "lock_xadd_m64",
        isa: Isa::X64,
        bytes: &[0xf0, 0x48, 0x0f, 0xc1, 0x07], // lock xadd [rdi], rax (actual: 136/136)
        native_max: 160,
        precise_max: 160,
    },
    BudgetCase {
        name: "lock_cmpxchg_m64",
        isa: Isa::X64,
        bytes: &[0xf0, 0x48, 0x0f, 0xb1, 0x37], // lock cmpxchg [rdi], rsi (actual: 144/144)
        native_max: 172,
        precise_max: 172,
    },
    // SSE / SSE2 / SSSE3
    BudgetCase {
        name: "addps_xmm",
        isa: Isa::X64,
        bytes: &[0x0f, 0x58, 0xc1], // addps xmm0, xmm1 (actual: 14/126)
        native_max: 18,
        precise_max: 148,
    },
    BudgetCase {
        name: "mulpd_xmm",
        isa: Isa::X64,
        bytes: &[0x66, 0x0f, 0x59, 0xc1], // mulpd xmm0, xmm1 (actual: 14/126)
        native_max: 18,
        precise_max: 148,
    },
    BudgetCase {
        name: "paddd_xmm",
        isa: Isa::X64,
        bytes: &[0x66, 0x0f, 0xfe, 0xc1], // paddd xmm0, xmm1 (actual: 14/14)
        native_max: 18,
        precise_max: 18,
    },
    BudgetCase {
        name: "pshufb_xmm",
        isa: Isa::X64,
        bytes: &[0x66, 0x0f, 0x38, 0x00, 0xc1], // pshufb xmm0, xmm1 (actual: 16/16)
        native_max: 20,
        precise_max: 20,
    },
    BudgetCase {
        name: "movdqu_load_xmm",
        isa: Isa::X64,
        bytes: &[0xf3, 0x0f, 0x6f, 0x07], // movdqu xmm0, [rdi] (actual: 14/14)
        native_max: 18,
        precise_max: 18,
    },
    BudgetCase {
        name: "ucomisd_xmm",
        isa: Isa::X64,
        bytes: &[0x66, 0x0f, 0x2e, 0xc1], // ucomisd xmm0, xmm1 (actual: 25/75)
        native_max: 32,
        precise_max: 90,
    },
    // AVX / AVX2
    BudgetCase {
        name: "vaddps_ymm",
        isa: Isa::X64,
        bytes: &[0xc5, 0xf4, 0x58, 0xc2], // vaddps ymm0, ymm1, ymm2 (actual: 29/187)
        native_max: 36,
        precise_max: 220,
    },
    BudgetCase {
        name: "vpaddd_ymm",
        isa: Isa::X64,
        bytes: &[0xc5, 0xf5, 0xfe, 0xc2], // vpaddd ymm0, ymm1, ymm2 (actual: 29/29)
        native_max: 36,
        precise_max: 36,
    },
    BudgetCase {
        name: "vmovdqu_load_ymm",
        isa: Isa::X64,
        bytes: &[0xc5, 0xfe, 0x6f, 0x07], // vmovdqu ymm0, [rdi] (actual: 26/26)
        native_max: 32,
        precise_max: 32,
    },
    BudgetCase {
        name: "vzeroupper",
        isa: Isa::X64,
        bytes: &[0xc5, 0xf8, 0x77], // vzeroupper (actual: 30/30)
        native_max: 36,
        precise_max: 36,
    },
    // BMI1 / BMI2
    BudgetCase {
        name: "andn_r64",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0xe0, 0xf2, 0xc1], // andn rax, rbx, rcx (actual: 23/23)
        native_max: 28,
        precise_max: 28,
    },
    BudgetCase {
        name: "rorx_r64",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe3, 0xfb, 0xf0, 0xc3, 0x07], // rorx rax, rbx, 7 (actual: 20/20)
        native_max: 24,
        precise_max: 24,
    },
    BudgetCase {
        name: "bextr_r64",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0xf0, 0xf7, 0xc3], // bextr rax, rbx, rcx (actual: 31/31)
        native_max: 38,
        precise_max: 38,
    },
    BudgetCase {
        name: "bzhi_r64",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0xf0, 0xf5, 0xc3], // bzhi rax, rbx, rcx (actual: 27/27)
        native_max: 34,
        precise_max: 34,
    },
    // FMA3 / F16C / AVX2 Gather (x86-64-v3)
    BudgetCase {
        name: "vfmadd213ps_xmm",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0x71, 0xa8, 0xc2], // vfmadd213ps xmm0, xmm1, xmm2 (actual: 18/105)
        native_max: 22,
        precise_max: 128,
    },
    BudgetCase {
        name: "vfmadd213pd_ymm",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0xf5, 0xa8, 0xc2], // vfmadd213pd ymm0, ymm1, ymm2 (actual: 33/106)
        native_max: 40,
        precise_max: 128,
    },
    BudgetCase {
        name: "vcvtph2ps_ymm",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0x7d, 0x13, 0xc1], // vcvtph2ps ymm0, xmm1 (actual: 27/106)
        native_max: 34,
        precise_max: 128,
    },
    BudgetCase {
        name: "vcvtps2ph_xmm",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe3, 0x7d, 0x1d, 0xc8, 0x00], // vcvtps2ph xmm0, ymm1, 0 (actual: 26/108)
        native_max: 32,
        precise_max: 130,
    },
    BudgetCase {
        name: "vpgatherdd_xmm",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0x69, 0x90, 0x04, 0x8f], // vpgatherdd xmm0, [rdi + xmm1*4], xmm2 (actual: 55/55)
        native_max: 68,
        precise_max: 68,
    },
    BudgetCase {
        name: "vgatherdps_ymm",
        isa: Isa::X64,
        bytes: &[0xc4, 0xe2, 0x6d, 0x92, 0x04, 0x8f], // vgatherdps ymm0, [rdi + ymm1*4], ymm2 (actual: 114/114)
        native_max: 138,
        precise_max: 138,
    },
    // 32-bit x86 hot path
    BudgetCase {
        name: "x86_add_mem_ret",
        isa: Isa::X86,
        bytes: &[0x03, 0x44, 0x24, 0x04, 0xc3], // add eax, [esp + 4]; ret (actual: 66/66)
        native_max: 80,
        precise_max: 80,
    },
];

#[test]
fn hot_x64_and_x86_instruction_counts_stay_within_budget() {
    let native_target = x64_target(false);
    let precise_target = x64_target(true);
    let mut violations = Vec::new();
    for case in HOT_CASES {
        let native_count = compile_inst_count(case.isa, case.bytes, native_target);
        let precise_count = compile_inst_count(case.isa, case.bytes, precise_target);
        eprintln!(
            "InstCount {:20} native={:3}/{:3} precise={:3}/{:3}",
            case.name, native_count, case.native_max, precise_count, case.precise_max
        );
        if native_count > case.native_max {
            violations.push(format!(
                "{} (native): {} > budget {}",
                case.name, native_count, case.native_max
            ));
        }
        if precise_count > case.precise_max {
            violations.push(format!(
                "{} (precise): {} > budget {}",
                case.name, precise_count, case.precise_max
            ));
        }
    }
    assert!(
        violations.is_empty(),
        "InstCount budget regression:\n{}",
        violations.join("\n")
    );
}
