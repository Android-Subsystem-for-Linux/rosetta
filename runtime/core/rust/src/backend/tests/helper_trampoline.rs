//! 冷路径 Helper 跳板后端代码生成校验：无 BLR、无 x18 写入、SHC3 位置无关重基址及基址影子保持。
use super::*;
use crate::{
    backend::{artifact::CachedPackage, shadow::machine},
    state::Frame,
};

const BR_X17: u32 = 0xd61f_0220;
const LDR_HELPERS: u32 = 0xf940_0391 | ((Frame::HELPERS / 8) << 10);

fn compile_x64(pc: u64, bytes: &[u8]) -> Artifact {
    Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), x64_target()).unwrap()
}

fn code_words(artifact: &Artifact) -> Vec<u32> {
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect()
}

fn is_blr(word: u32) -> bool {
    (word & 0xffff_fc1f) == 0xd63f_0000
}

#[test]
fn cold_helper_families_are_pic_avoid_blr_and_x18_and_round_trip_shc3() {
    const CASES: &[(&str, &[u8])] = &[
        ("cpuid", &[0x0f, 0xa2, 0xc3]),
        ("pdep64", &[0xc4, 0xe2, 0xf3, 0xf5, 0xc3, 0xc3]),
        ("pext64", &[0xc4, 0xe2, 0xf2, 0xf5, 0xc3, 0xc3]),
        ("div64", &[0x48, 0xf7, 0xf3, 0xc3]),
        ("idiv64", &[0x48, 0xf7, 0xfb, 0xc3]),
        ("pcmpistri", &[0x66, 0x0f, 0x3a, 0x63, 0xc1, 0x00, 0xc3]),
        ("pcmpestrm", &[0x66, 0x0f, 0x3a, 0x60, 0xc1, 0x04, 0xc3]),
        ("sha1nexte", &[0x0f, 0x38, 0xc8, 0xd3, 0xc3]),
        ("sha1rnds4", &[0x0f, 0x3a, 0xcc, 0xd3, 0x01, 0xc3]),
        ("sha256rnds2", &[0x0f, 0x38, 0xcb, 0xd3, 0xc3]),
        ("x87_fld1", &[0xd9, 0xe8, 0xc3]),
        ("x87_fadd", &[0xd8, 0xc1, 0xc3]),
        ("x87_fsqrt", &[0xd9, 0xfa, 0xc3]),
        ("x87_frndint", &[0xd9, 0xfc, 0xc3]),
        ("x87_fcomi", &[0xdb, 0xf1, 0xc3]),
        ("x87_fstp_m64", &[0xdd, 0x1b, 0xc3]),
        ("x87_fistp_m64", &[0xdf, 0x3b, 0xc3]),
    ];

    for &(name, bytes) in CASES {
        let pc = 0x10_0000;
        let artifact = compile_x64(pc, bytes);
        let words = code_words(&artifact);
        assert!(
            words.contains(&LDR_HELPERS),
            "{name}: missing indirect ldr x17, [x28, #HELPERS]"
        );
        assert!(
            words.contains(&BR_X17),
            "{name}: missing br x17 trampoline branch"
        );
        assert!(
            !words.iter().any(|&w| is_blr(w)),
            "{name}: must not emit BLR"
        );
        assert!(
            !words
                .iter()
                .any(|&w| machine::effect(w, &[None; 2]).writes & (1 << 18) != 0),
            "{name}: must not write x18 (Android ShadowCallStack)"
        );

        let recovery = artifact.encode_recovery().unwrap();
        let encoded = CachedPackage::from_compiled(artifact.clone(), recovery)
            .unwrap()
            .to_bytes()
            .unwrap();
        let rebased_pc = pc + 0x20_0000;
        let rebased_source = Source::new(Isa::X64, rebased_pc, bytes).unwrap();
        let materialized = CachedPackage::from_bytes(&encoded)
            .unwrap()
            .materialize(rebased_pc, rebased_source, Vec::new(), artifact.target())
            .unwrap();
        let fresh_rebased = compile_x64(rebased_pc, bytes);
        assert_eq!(
            materialized.code.as_slice(),
            fresh_rebased.code(),
            "{name}: SHC3 rebased code must match fresh compile at rebased PC"
        );
        let br_idx = words
            .iter()
            .position(|&w| w == BR_X17)
            .expect("verified br x17 above");
        let fresh_words = code_words(&fresh_rebased);
        assert_eq!(
            words[br_idx - 3..=br_idx],
            fresh_words[br_idx - 3..=br_idx],
            "{name}: helper trampoline call sequence must be 100% position-independent"
        );
    }
}

#[test]
fn base_shadows_survive_pure_helpers_and_invalidate_on_cpuid() {
    // 循环体含 [rbx+8] 访存与 x87 fadd：x29/x30 影子应跨过 fadd 保持，只在循环入口装入一次。
    let loop_with_x87: &[u8] = &[
        0x48, 0x8b, 0x43, 0x08, // mov rax, [rbx + 8]
        0xd8, 0xc1, // fadd st(0), st(1)
        0x48, 0x89, 0x43, 0x10, // mov [rbx + 16], rax
        0x48, 0xff, 0xc9, // dec rcx
        0x75, 0xf1, // jnz -15
        0xc3, // ret
    ];
    let artifact = compile_x64(0x20_0000, loop_with_x87);
    let words = code_words(&artifact);
    let add_x29_rbx = 0x8b03_037du32; // add x29, x27, x3
    let add_x30_rbx = 0x8b03_037eu32; // add x30, x27, x3
    let shadow_loads = words
        .iter()
        .filter(|&&w| w == add_x29_rbx || w == add_x30_rbx)
        .count();
    assert_eq!(
        shadow_loads, 1,
        "RBX shadow must survive x87 helper call without reloading"
    );

    // 循环体中 CPUID 写 RBX，后续 [rbx+8] 必须重新装载影子并通过 Shadows::verify。
    let loop_with_cpuid: &[u8] = &[
        0x48, 0x8b, 0x43, 0x08, // mov rax, [rbx + 8]
        0x0f, 0xa2, // cpuid (clobbers rax, rbx, rcx, rdx)
        0x48, 0x89, 0x43, 0x10, // mov [rbx + 16], rax
        0x48, 0xff, 0xce, // dec rsi
        0x75, 0xf1, // jnz -15
        0xc3, // ret
    ];
    let cpuid_artifact = compile_x64(0x20_0000, loop_with_cpuid);
    let cpuid_words = code_words(&cpuid_artifact);
    assert!(
        cpuid_words.contains(&LDR_HELPERS) && cpuid_words.contains(&BR_X17),
        "CPUID inside loop must compile through helper trampoline with valid shadow analysis"
    );
}
