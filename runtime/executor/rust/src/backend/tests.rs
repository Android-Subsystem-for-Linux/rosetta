//! 后端 x64 标志活跃性、延迟记录、栈恢复与向量发射回归测试。
mod d5_fusion;
mod d5_vector;
mod helper_trampoline;
mod interwork_features;
mod soft_mmu;
mod soft_mmu_fast_path;
mod tso;

use super::*;
use crate::{
    recovery::{Location, NativeState},
    state::Frame,
    target::{A64Features, X64AddressWidth, X64FastRound},
};

fn x64_target() -> Target {
    let features = A64Features::new(false, false).with_crc(true);
    Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48)
}

fn words_for_pc(artifact: &Artifact, pc: u64) -> Vec<u32> {
    let mut words = Vec::new();
    for point in artifact.state_points() {
        if point.pc == Pc::Guest(pc) {
            for &chunk in artifact.code()[point.start as usize..point.end as usize]
                .as_chunks::<4>()
                .0
            {
                words.push(u32::from_le_bytes(chunk));
            }
        }
    }
    words
}

fn decode_sequence(start: u64, mut bytes: &[u8]) -> Vec<Instruction> {
    let mut pc = start;
    let mut instructions = Vec::new();
    while !bytes.is_empty() {
        let instruction = frontend::x64::decode(bytes, pc).unwrap();
        let len = usize::from(instruction.length);
        pc += len as u64;
        bytes = &bytes[len..];
        instructions.push(instruction);
    }
    instructions
}

#[test]
fn vector_compare_and_test_kill_prior_flags_and_reset_preserved_carry() {
    // 活跃性：UCOMIS*/PTEST/VUCOMIS*/VPTEST/VTESTPS 写全部标志，前驱 ADD 标志应判死。
    for simd in [
        &[0x0f, 0x2e, 0xc1][..],             // ucomiss xmm0, xmm1
        &[0x66, 0x0f, 0x38, 0x17, 0xc1][..], // ptest xmm0, xmm1
        &[0xc5, 0xf8, 0x2e, 0xc1][..],       // vucomiss xmm0, xmm1
        &[0xc4, 0xe2, 0x79, 0x17, 0xc1][..], // vptest xmm0, xmm1
        &[0xc4, 0xe2, 0x7d, 0x0e, 0xc1][..], // vtestps ymm0, ymm1
    ] {
        let mut bytes = vec![0x48, 0x01, 0xd8]; // add rax, rbx
        bytes.extend_from_slice(simd);
        bytes.push(0xc3); // ret
        let instructions = decode_sequence(0x1000, &bytes);
        let (dead_flags, _) =
            Compiler::x64_flag_plan(Isa::X64, &instructions, &BTreeSet::new(), &[], true);
        assert!(dead_flags[0], "ADD flags should be dead before {simd:02x?}");
        assert!(!dead_flags[1], "{simd:02x?} must not be flag-elided");
    }

    // 延迟记录：inc rax 置 known_preserved_carry 后经 ucomiss(+xorps) 或 ptest 清零 x22，
    // 后续 adc 不得再生成 `ubfx x26, x22, 6, 1`（0xd346_1ada）。
    const UBFX_X26_X22_6_1: u32 = 0xd346_1ada;
    for middle in [
        &[0x66, 0x0f, 0x38, 0x17, 0xc1][..],       // ptest xmm0, xmm1
        &[0x0f, 0x2e, 0xc1, 0x0f, 0x57, 0xd3][..], // ucomiss xmm0, xmm1; xorps xmm2, xmm3
    ] {
        let mut bytes = vec![0x48, 0xff, 0xc0]; // inc rax
        bytes.extend_from_slice(middle);
        let adc_pc = 0x1000 + bytes.len() as u64;
        bytes.extend_from_slice(&[0x48, 0x11, 0xcb, 0xc3]); // adc rbx, rcx; ret
        let artifact =
            Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), x64_target()).unwrap();
        let adc_words = words_for_pc(&artifact, adc_pc);
        assert!(!adc_words.is_empty());
        assert!(
            !adc_words.contains(&UBFX_X26_X22_6_1),
            "stale preserved-carry fast path emitted after {middle:02x?}"
        );
    }
}

#[test]
fn pushf_tests_full_deferred_tag_including_bittest_and_cmpxchg8b_patches() {
    const AND_W16_W22_FFF: u32 = 0x1200_2ed0;
    for (prefix, prefix_len) in [
        (&[0x48, 0x0f, 0xa3, 0xc8][..], 4u64), // bt rax, rcx
        (&[0x0f, 0xc7, 0x0b][..], 3u64),       // cmpxchg8b [rbx]
    ] {
        let mut bytes = prefix.to_vec();
        bytes.extend_from_slice(&[0x9c, 0xc3]); // pushfq; ret
        let artifact =
            Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), x64_target()).unwrap();
        let pushf_words = words_for_pc(&artifact, 0x1000 + prefix_len);
        assert!(
            pushf_words.iter().any(|&w| w & 0xff00_001f == 0x3400_0016),
            "pushfq should branch with cbz w22"
        );
        assert!(
            !pushf_words.contains(&AND_W16_W22_FFF),
            "pushfq must not mask w22 to 0xfff"
        );
    }
}

#[test]
fn crc32_r64_rm8_emits_byte_load_and_crc32cb() {
    // F2 48 0F 38 F0 03: crc32 rax, byte ptr [rbx]; ret
    let bytes = [0xf2, 0x48, 0x0f, 0x38, 0xf0, 0x03, 0xc3];
    let artifact =
        Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), x64_target()).unwrap();
    let crc_words = words_for_pc(&artifact, 0x1000);
    const LDRB_W23_X16: u32 = 0x3940_0217;
    const LDR_X23_X16: u32 = 0xf940_0217;
    const CRC32CB_W23_W0_W23: u32 = 0x1ad7_5017;
    const CRC32CX_W23_W0_X23: u32 = 0x9ad7_5c17;
    assert!(crc_words.contains(&LDRB_W23_X16));
    assert!(crc_words.contains(&CRC32CB_W23_W0_W23));
    assert!(!crc_words.contains(&LDR_X23_X16));
    assert!(!crc_words.contains(&CRC32CX_W23_W0_X23));
}

#[test]
fn popf_recovers_rsp_from_displaced_hardware_register_not_stale_frame() {
    // popfq; ret
    let artifact = Compiler::compile(
        Source::new(Isa::X64, 0x1000, [0x9d, 0xc3]).unwrap(),
        x64_target(),
    )
    .unwrap();
    assert!(artifact.layouts().iter().all(|layout| {
        !layout.bindings.iter().any(|binding| {
            binding.register == Register::Gpr(4)
                && binding.location == Location::Frame(Register::Gpr(4))
        })
    }));
    let commit_window = artifact
        .state_points()
        .iter()
        .find(|point| {
            point.pc == Pc::Guest(0x1000) && {
                let layout = &artifact.layouts()[point.layout as usize];
                layout.preserve_deferred
                    && layout.bindings.iter().any(|binding| {
                        binding.register == Register::Gpr(4)
                            && binding.location
                                == Location::Displaced {
                                    hardware: 4,
                                    delta: -8,
                                }
                    })
            }
        })
        .expect("popfq commit window uses displaced RSP recovery");

    let mut saved = Frame::new(Isa::X64);
    saved.gpr[4] = 0xdead_beef; // 块入口陈旧 Frame.gpr[4]
    saved.flags = 0x246;
    let mut native = NativeState {
        gpr: [0; 31],
        sp: 0,
        pc: 0,
        flags: 0,
        q: [[0; 16]; 32],
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    };
    native.gpr[4] = 0x7000_0008; // add x4, x4, 8 之后的硬件 RSP
    let recovered = artifact
        .recover(commit_window.start, &native, &saved, false)
        .unwrap();
    assert_eq!(recovered.pc, 0x1000);
    assert_eq!(recovered.gpr[4], 0x7000_0000);
    assert_eq!(recovered.flags, 0x246);
}

#[test]
fn vector_mask_memory_handles_constant_noncanonical_address_without_leaking_state() {
    // entry = 0x0000_7fff_ffff_ff00，[rip + 0x1000] = 0x0000_8000_0000_0f09（48 位非 canonical）。
    let entry = 0x0000_7fff_ffff_ff00u64;
    for bytes in [
        // vmaskmovps xmm0, xmm1, [rip + 0x1000]; nop; ret
        [
            0xc4, 0xe2, 0x71, 0x2c, 0x05, 0x00, 0x10, 0x00, 0x00, 0x90, 0xc3,
        ],
        // vmaskmovps ymm0, ymm1, [rip + 0x1000]; nop; ret
        [
            0xc4, 0xe2, 0x75, 0x2c, 0x05, 0x00, 0x10, 0x00, 0x00, 0x90, 0xc3,
        ],
    ] {
        let artifact =
            Compiler::compile(Source::new(Isa::X64, entry, bytes).unwrap(), x64_target()).unwrap();
        let nop_point = artifact
            .state_points()
            .iter()
            .find(|point| point.pc == Pc::Guest(entry + 9))
            .expect("following nop has state point");
        assert_eq!(
            artifact.layouts()[nop_point.layout as usize].saved_vectors,
            0,
            "saved_vectors must not leak after masked vector memory"
        );
    }
}

#[test]
fn precise_packed_round_inspects_all_upper_lanes() {
    let target = x64_target().with_x64_fast_round(X64FastRound::Precise);
    let ins_from_v16 = |lane: u32, size: u32| -> u32 {
        let imm5 = 1 << size;
        let imm4 = lane << size;
        0x6e00_0400 | (imm5 << 16) | (imm4 << 11) | (16 << 5) | 18
    };

    // roundps xmm0, xmm1, 0; ret -> 检查 lane 1, 2, 3
    let ps = Compiler::compile(
        Source::new(Isa::X64, 0x1000, [0x66, 0x0f, 0x3a, 0x08, 0xc1, 0x00, 0xc3]).unwrap(),
        target,
    )
    .unwrap();
    let ps_words = words_for_pc(&ps, 0x1000);
    for lane in 1..4 {
        assert!(
            ps_words.contains(&ins_from_v16(lane, 2)),
            "roundps missing precise status extraction for lane {lane}"
        );
    }

    // roundpd xmm0, xmm1, 0; ret -> 检查 lane 1
    let pd = Compiler::compile(
        Source::new(Isa::X64, 0x1000, [0x66, 0x0f, 0x3a, 0x09, 0xc1, 0x00, 0xc3]).unwrap(),
        target,
    )
    .unwrap();
    let pd_words = words_for_pc(&pd, 0x1000);
    assert!(
        pd_words.contains(&ins_from_v16(1, 3)),
        "roundpd missing precise status extraction for lane 1"
    );

    // vroundps ymm0, ymm1, 0; ret -> 256 位双半部均检查高 lane
    let vps = Compiler::compile(
        Source::new(Isa::X64, 0x1000, [0xc4, 0xe3, 0x7d, 0x08, 0xc1, 0x00, 0xc3]).unwrap(),
        target,
    )
    .unwrap();
    let vps_words = words_for_pc(&vps, 0x1000);
    for lane in 1..4 {
        let count = vps_words
            .iter()
            .filter(|&&w| w == ins_from_v16(lane, 2))
            .count();
        assert_eq!(
            count, 2,
            "vroundps should inspect lane {lane} in both 128-bit halves"
        );
    }
}

#[test]
fn vex_and_avx_sequences_do_not_flush_deferred_flags_or_clobber_nzcv() {
    use crate::state::Frame;
    // add rax, rbx; vmovdqu ymm0, [rsi]; vmovdqu ymm1, [rdi]; vpaddd ymm0, ymm0, ymm1;
    // vpxor ymm2, ymm2, ymm0; vmovdqu [rdx], ymm0; vzeroupper; ret
    let avx_seq: &[u8] = &[
        0x48, 0x01, 0xd8, // add rax, rbx
        0xc5, 0xfe, 0x6f, 0x06, // vmovdqu ymm0, [rsi]
        0xc5, 0xfe, 0x6f, 0x0f, // vmovdqu ymm1, [rdi]
        0xc5, 0xfd, 0xfe, 0xc1, // vpaddd ymm0, ymm0, ymm1
        0xc5, 0xed, 0xef, 0xd0, // vpxor ymm2, ymm2, ymm0
        0xc5, 0xfe, 0x7f, 0x02, // vmovdqu [rdx], ymm0
        0xc5, 0xf8, 0x77, // vzeroupper
        0xc3, // ret
    ];
    let artifact = Compiler::compile(
        Source::new(Isa::X64, 0x1000, avx_seq).unwrap(),
        x64_target(),
    )
    .unwrap();
    let words: Vec<u32> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect();
    let stp_deferred_lo = 0xa900_5393 | ((Frame::DEFERRED / 8) << 15);
    let stp_deferred_hi = 0xa900_5b95 | (((Frame::DEFERRED + 16) / 8) << 15);
    let flushes = words
        .iter()
        .filter(|&&w| w == stp_deferred_lo || w == stp_deferred_hi)
        .count();
    assert_eq!(
        flushes, 0,
        "VEX/AVX/VZEROUPPER sequence must not flush Frame.deferred: {words:08x?}"
    );
    // vzeroupper 只清一次 v16，随后直接 16 条 str q16 写入高半部。
    let vzeroupper_words = words_for_pc(&artifact, 0x1017);
    const EOR_V16_ZERO: u32 = 0x6e30_1e10;
    assert_eq!(
        vzeroupper_words
            .iter()
            .filter(|&&w| w == EOR_V16_ZERO)
            .count(),
        1,
        "vzeroupper should zero v16 once before the 16 stores: {vzeroupper_words:08x?}"
    );
    assert_eq!(vzeroupper_words.len(), 17);

    // vcomiss 仍改写延迟记录（x22=0），其后需要 preserve_deferred 的 shl 必须先写回 Frame.deferred。
    let vcomiss_then_shl: &[u8] = &[
        0xc5, 0xf8, 0x2f, 0xc1, // vcomiss xmm0, xmm1
        0x48, 0xd3, 0xe0, // shl rax, cl
        0xc3, // ret
    ];
    let vcomiss_artifact = Compiler::compile(
        Source::new(Isa::X64, 0x1000, vcomiss_then_shl).unwrap(),
        x64_target(),
    )
    .unwrap();
    let shl_words = words_for_pc(&vcomiss_artifact, 0x1004);
    assert!(
        shl_words.contains(&stp_deferred_lo) && shl_words.contains(&stp_deferred_hi),
        "vcomiss must dirty x64_deferred_dirty so subsequent shl flushes Frame.deferred"
    );

    // VexMemory 与 X64ZeroUpper 不破坏 NZCV：cmp rax, rbx; vmovdqu ymm0, [rsi]; vzeroupper; je +0x40 应直走原生 B.EQ。
    let keep_nzcv: &[u8] = &[
        0x48, 0x39, 0xd8, // cmp rax, rbx
        0xc5, 0xfe, 0x6f, 0x06, // vmovdqu ymm0, [rsi]
        0xc5, 0xf8, 0x77, // vzeroupper
        0x74, 0x40, // je +0x40
        0xc3, // ret
    ];
    let nzcv_artifact = Compiler::compile(
        Source::new(Isa::X64, 0x1000, keep_nzcv).unwrap(),
        x64_target(),
    )
    .unwrap();
    let je_words = words_for_pc(&nzcv_artifact, 0x100a);
    assert!(
        je_words.iter().any(|&w| (w & 0xff00_001f) == 0x5400_0000),
        "je after vmovdqu + vzeroupper should reuse live NZCV via b.eq: {je_words:08x?}"
    );
}
