//! Soft-MMU 后端代码发射回归测试：内联序列编码、NZCV 保留、冷桩/跨页描述符、写回、独占区与 x64/x86 覆盖。

use super::*;
use crate::backend::artifact::CachedPackage;
use crate::soft_mmu::{
    DecodedCrossDesc, SOFT_MMU_BRK_CACHE_READ, SOFT_MMU_BRK_CACHE_WRITE, SOFT_MMU_BRK_OOB_READ,
    SOFT_MMU_BRK_OOB_WRITE, SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE, SoftMmuCrossDesc,
    SoftMmuMode, SoftMmuOp, SoftMmuPlan, TargetSlot,
};

const ROR_X16_12: u32 = 0x93d0_3210;
const LDR_PTE_X17: u32 = 0xf870_5a31;
const ROR_X16_52: u32 = 0x93d0_d210;
const SUB_X16_X16_X27: u32 = 0xcb1b_0210;

fn a64_target() -> Target {
    let features = A64Features::new(true, false);
    Target::new(features, features).unwrap()
}

fn x86_target() -> Target {
    x64_target()
}

fn a64_source(pc: u64, words: &[u32]) -> Source {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    Source::new(Isa::A64, pc, bytes).unwrap()
}

fn all_words(artifact: &Artifact) -> Vec<u32> {
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&chunk| u32::from_le_bytes(chunk))
        .collect()
}

fn brk_word(imm: u16) -> u32 {
    0xd420_0000 | (u32::from(imm) << 5)
}

fn str_x16_frame_word(offset: u32) -> u32 {
    0xf900_0000 | ((offset / 8) << 10) | (28 << 5) | 16
}

fn ldr_x17_frame_word(offset: u32) -> u32 {
    0xf940_0000 | ((offset / 8) << 10) | (28 << 5) | 17
}

fn is_nzcv_writing(word: u32) -> bool {
    // ADDS/SUBS (imm/shifted/extended): op=x, S=1 (bit 29) & bits[28:24] == 10001 / 01011
    let add_sub_imm_s = (word & 0x3f00_0000) == 0x3100_0000;
    let add_sub_reg_s = (word & 0x3f20_0000) == 0x2b00_0000 || (word & 0x3f20_0000) == 0x2b20_0000;
    // ANDS (imm/shifted)
    let ands_imm = (word & 0x7f80_0000) == 0x7200_0000;
    let ands_reg = (word & 0x7f00_0000) == 0x6a00_0000;
    add_sub_imm_s || add_sub_reg_s || ands_imm || ands_reg
}

fn assert_all_soft_mmu_brks_are_memory_points(artifact: &Artifact) {
    let words = all_words(artifact);
    for (idx, &word) in words.iter().enumerate() {
        if (word & 0xffe0_001f) == 0xd420_0000 {
            let imm = ((word >> 5) & 0xffff) as u16;
            if (SOFT_MMU_BRK_SLOW_READ..=SOFT_MMU_BRK_CACHE_WRITE).contains(&imm) {
                let byte_off = (idx * 4) as u32;
                let point = artifact
                    .state_points()
                    .iter()
                    .find(|p| p.start <= byte_off && byte_off < p.end)
                    .unwrap_or_else(|| {
                        panic!("BRK #{imm:#x} at offset {byte_off:#x} has no StatePoint")
                    });
                assert!(
                    point.memory,
                    "BRK #{imm:#x} at offset {byte_off:#x} must have StatePoint.memory == true"
                );
            }
        }
    }
}

#[test]
fn direct_mode_is_bit_identical_to_default_compile() {
    // A64: ldr x0, [x1, #8]; str x2, [x3]; ret
    let a64 = a64_source(0x1000, &[0xf940_0420, 0xf900_0062, 0xd65f_03c0]);
    let default_a64 = Compiler::compile(a64.clone(), a64_target()).unwrap();
    let direct_a64 = Compiler::compile_with(a64, a64_target(), SoftMmuMode::Direct).unwrap();
    assert_eq!(default_a64.code(), direct_a64.code());
    assert_eq!(default_a64.state_points(), direct_a64.state_points());
    assert!(!direct_a64.has_soft_mmu());

    // x64: mov rax, [rbx+8]; add [rcx], rax; ret
    let x64_bytes = vec![0x48, 0x8b, 0x43, 0x08, 0x48, 0x01, 0x01, 0xc3];
    let x64 = Source::new(Isa::X64, 0x2000, x64_bytes).unwrap();
    let default_x64 = Compiler::compile(x64.clone(), x64_target()).unwrap();
    let direct_x64 = Compiler::compile_with(x64, x64_target(), SoftMmuMode::Direct).unwrap();
    assert_eq!(default_x64.code(), direct_x64.code());
    assert!(!direct_x64.has_soft_mmu());
}

#[test]
fn a64_deopt_emits_inline_soft_mmu_preserving_nzcv_and_cross_desc() {
    // 0x1000: ldr x0, [x1, #8] (deopted)
    // 0x1004: str w2, [x3]     (not deopted)
    // 0x1008: ret
    let src = a64_source(0x1000, &[0xf940_0420, 0xb900_0062, 0xd65f_03c0]);
    let mut plan = SoftMmuPlan::default();
    plan.deopt_pcs.insert(0x1000);
    let artifact = Compiler::compile_with(src, a64_target(), SoftMmuMode::Deopt(&plan)).unwrap();

    assert!(artifact.has_soft_mmu());
    assert!(!artifact.rebase_safe);
    assert_all_soft_mmu_brks_are_memory_points(&artifact);

    let load_words = words_for_pc(&artifact, 0x1000);
    let ror12_pos = load_words
        .iter()
        .position(|&w| w == ROR_X16_12)
        .expect("deopted load must emit ROR X16,#12");
    assert_eq!(load_words[ror12_pos + 1], LDR_PTE_X17);
    assert_eq!(load_words[ror12_pos + 2], ROR_X16_52);
    assert!(load_words.contains(&ldr_x17_frame_word(Frame::WINDOW_SIZE)));
    assert!(load_words.contains(&ldr_x17_frame_word(Frame::PAGE_TABLE)));
    // 内联转换序列不得写 NZCV。
    assert!(
        load_words.iter().all(|&w| !is_nzcv_writing(w)),
        "Soft-MMU inline sequence must not clobber NZCV"
    );
    // 冷桩包含 BRK #0x7000 (slow read) 与 BRK #0x7002 (OOB read)。
    assert!(load_words.contains(&brk_word(SOFT_MMU_BRK_SLOW_READ)));
    assert!(load_words.contains(&brk_word(SOFT_MMU_BRK_OOB_READ)));

    // 校验 `.Lslow_cross` 内嵌的 8 字节对齐描述符：GprLoad 8B -> HwGpr(0)。
    let code = artifact.code();
    let trampoline_ldr = ldr_x17_frame_word(Frame::SOFT_MMU_TRAMPOLINE);
    let words = all_words(&artifact);
    let tramp_idx = words
        .iter()
        .position(|&w| w == trampoline_ldr)
        .expect("cross stub must load Frame::SOFT_MMU_TRAMPOLINE");
    assert_eq!(words[tramp_idx + 1], 0xd61f_0220, "expected BR X17");
    let desc_offset = (tramp_idx + 2) * 4;
    assert_eq!(desc_offset % 8, 0, "embedded DESC must be 8-byte aligned");
    let desc_raw = u64::from_le_bytes(code[desc_offset..desc_offset + 8].try_into().unwrap());
    let Some(DecodedCrossDesc::Normal(desc)) = SoftMmuCrossDesc(desc_raw).decode() else {
        panic!("expected Normal cross descriptor");
    };
    assert_eq!(desc.op, SoftMmuOp::GprLoad);
    assert_eq!(desc.size_log2, 3);
    assert_eq!(desc.target0, TargetSlot::HwGpr(0));
    assert_eq!(desc.wb_target, TargetSlot::None);
    // `.Lret + 0` 为 `BRK #0x7000`。
    assert_eq!(words[tramp_idx + 4], brk_word(SOFT_MMU_BRK_SLOW_READ));

    // 未去优化的 0x1004 保持直接窗口访存，不发 Soft-MMU。
    let store_words = words_for_pc(&artifact, 0x1004);
    assert!(!store_words.contains(&ROR_X16_12));
}

#[test]
fn single_step_emits_soft_mmu_ea_store_and_disables_chaining() {
    let a64 = a64_source(0x1000, &[0xf940_0020]); // ldr x0, [x1]
    let artifact = Compiler::compile_with(a64, a64_target(), SoftMmuMode::SingleStep).unwrap();
    assert!(artifact.has_soft_mmu());
    assert!(artifact.chain_offset().is_none());
    let words = all_words(&artifact);
    assert!(
        words.contains(&str_x16_frame_word(Frame::SOFT_MMU_EA)),
        "SingleStep must store guest_ea into Frame::SOFT_MMU_EA"
    );
    assert_all_soft_mmu_brks_are_memory_points(&artifact);

    let x64 = Source::new(Isa::X64, 0x2000, vec![0x48, 0x8b, 0x03]).unwrap(); // mov rax, [rbx]
    let x64_art = Compiler::compile_with(x64, x64_target(), SoftMmuMode::SingleStep).unwrap();
    assert!(x64_art.has_soft_mmu());
    assert!(x64_art.chain_offset().is_none());
    assert!(all_words(&x64_art).contains(&str_x16_frame_word(Frame::SOFT_MMU_EA)));
    assert_all_soft_mmu_brks_are_memory_points(&x64_art);
}

#[test]
fn a64_writeback_uses_displaced_sp_and_never_guest_address() {
    // 0x1000: ldr x0, [sp], #16       (0xf841_07e0)
    // 0x1004: stp x1, x2, [sp, #-16]! (0xa9bf_0be1)
    // 0x1008: ldr x16, [x17], #8      (0xf840_8630)
    // 0x100c: ld1 {v0.16b}, [x1], #16 (0x4cdf_7020)
    // 0x1010: ret                     (0xd65f_03c0)
    let src = a64_source(
        0x1000,
        &[
            0xf841_07e0,
            0xa9bf_0be1,
            0xf840_8630,
            0x4cdf_7020,
            0xd65f_03c0,
        ],
    );
    let mut plan = SoftMmuPlan::default();
    plan.deopt_pcs.extend([0x1000, 0x1004, 0x1008, 0x100c]);
    let artifact = Compiler::compile_with(src, a64_target(), SoftMmuMode::Deopt(&plan)).unwrap();
    assert_all_soft_mmu_brks_are_memory_points(&artifact);

    // 全部 Soft-MMU 写回禁止使用 Location::GuestAddress。
    for layout in artifact.layouts() {
        for binding in &layout.bindings {
            assert!(
                !matches!(binding.location, Location::GuestAddress(_)),
                "Soft-MMU artifact must not use Location::GuestAddress: {binding:?}"
            );
        }
    }
    // SP 写回必须发布 DisplacedSp(16) 与 DisplacedSp(-16)。
    assert!(artifact.layouts().iter().any(|l| {
        l.bindings
            .iter()
            .any(|b| b.register == Register::Sp && b.location == Location::DisplacedSp(16))
    }));
    assert!(artifact.layouts().iter().any(|l| {
        l.bindings
            .iter()
            .any(|b| b.register == Register::Sp && b.location == Location::DisplacedSp(-16))
    }));

    // LD1 {v0.16b}, [x1], #16 的快路径剥离 bit 23（0x4c40_7200 = ld1 {v0.16b}, [x16]）。
    let ld1_words = words_for_pc(&artifact, 0x100c);
    assert!(
        ld1_words.contains(&0x4c40_7200),
        "LD1 fast path must strip post-index bit 23 and use Rn=x16"
    );
}

#[test]
fn a64_exclusive_preresolved_fast_path_and_atomic_sync_fallback() {
    // 经典无混合访存 CAS 循环：
    // 0x1000: ldaxr w1, [x0] (0x885f_fc01)
    // 0x1004: cmp w1, w2     (0x6b02_003f)
    // 0x1008: b.ne +12       (0x5400_0061 -> 0x1014)
    // 0x100c: stlxr w3, w4, [x0] (0x8803_fc04)
    // 0x1010: cbnz w3, -16   (0x35ff_ff83 -> 0x1000)
    // 0x1014: ret            (0xd65f_03c0)
    let fast_src = a64_source(
        0x1000,
        &[
            0x885f_fc01,
            0x6b02_003f,
            0x5400_0061,
            0x8803_fc04,
            0x35ff_ff83,
            0xd65f_03c0,
        ],
    );
    let mut plan = SoftMmuPlan::default();
    plan.deopt_pcs.insert(0x1000);
    let fast_art =
        Compiler::compile_with(fast_src, a64_target(), SoftMmuMode::Deopt(&plan)).unwrap();
    assert!(fast_art.has_soft_mmu());
    assert!(fast_art.has_a64_exclusive());
    assert!(
        !fast_art.needs_atomic_sync(),
        "pure LL/SC loop should use PreResolved carrier, not AtomicSync"
    );
    assert_all_soft_mmu_brks_are_memory_points(&fast_art);
    // `stlxr` 处包含冷路径 `BRK #0x7001`（`!EFF_W` 写权限退场）。
    assert!(words_for_pc(&fast_art, 0x100c).contains(&brk_word(SOFT_MMU_BRK_SLOW_WRITE)));

    // SingleStep 下的纯 LL/SC 独占区也必须走 PreResolved（零 LDXR..STXR 间访存，防止真机清空 monitor）。
    let ss_src = a64_source(0x1000, &[0x885f_fc01, 0x1100_0421, 0x8803_fc01]);
    let ss_art = Compiler::compile_with(ss_src, a64_target(), SoftMmuMode::SingleStep).unwrap();
    assert!(ss_art.has_soft_mmu());
    assert!(ss_art.has_a64_exclusive());
    assert!(!ss_art.needs_atomic_sync());
    assert!(words_for_pc(&ss_art, 0x1008).contains(&brk_word(SOFT_MMU_BRK_SLOW_WRITE)));
    assert_all_soft_mmu_brks_are_memory_points(&ss_art);

    // 混合访存独占区：LDXR 与 STXR 之间夹杂普通 LDR -> 回退 `AtomicSync`。
    // 0x1000: ldaxr w1, [x0]
    // 0x1004: ldr w5, [x6]   (0xb940_00c5)
    // 0x1008: stlxr w3, w4, [x0]
    // 0x100c: ret
    let mixed_src = a64_source(
        0x1000,
        &[0x885f_fc01, 0xb940_00c5, 0x8803_fc04, 0xd65f_03c0],
    );
    let mixed_art =
        Compiler::compile_with(mixed_src, a64_target(), SoftMmuMode::Deopt(&plan)).unwrap();
    assert!(mixed_art.has_soft_mmu());
    assert!(mixed_art.has_a64_exclusive());
    assert!(
        mixed_art.needs_atomic_sync(),
        "mixed memory inside LDXR..STXR must fall back to AtomicSync"
    );
    assert!(
        mixed_art
            .atomic_resumes()
            .iter()
            .any(|&(pc, _)| pc == 0x1000),
        "AtomicSync exclusive block must register entry_pc atomic resume"
    );
    assert_all_soft_mmu_brks_are_memory_points(&mixed_art);
}

#[test]
fn a64_cache_ops_record_guest_ea_and_prefetch_is_nop() {
    // 0x1000: ic ivau, x0     (0xd50b_7520)
    // 0x1004: dc cvau, x1     (0xd50b_7b21)
    // 0x1008: dc civac, x2    (0xd50b_7e22)
    // 0x100c: dc zva, x3      (0xd50b_7423)
    // 0x1010: prfm pldl1keep, [x4] (0xf980_0080)
    // 0x1014: ret             (0xd65f_03c0)
    let src = a64_source(
        0x1000,
        &[
            0xd50b_7520,
            0xd50b_7b21,
            0xd50b_7e22,
            0xd50b_7423,
            0xf980_0080,
            0xd65f_03c0,
        ],
    );
    let mut plan = SoftMmuPlan::default();
    plan.deopt_pcs
        .extend([0x1000, 0x1004, 0x1008, 0x100c, 0x1010]);
    let artifact = Compiler::compile_with(src, a64_target(), SoftMmuMode::Deopt(&plan)).unwrap();
    assert_all_soft_mmu_brks_are_memory_points(&artifact);

    let ic_words = words_for_pc(&artifact, 0x1000);
    assert!(ic_words.contains(&brk_word(SOFT_MMU_BRK_CACHE_READ)));
    assert!(
        !ic_words.contains(&SUB_X16_X16_X27),
        "IC IVAU in Soft-MMU must not derive guest_ea by subtracting x27 from alias_va"
    );
    assert!(words_for_pc(&artifact, 0x1004).contains(&brk_word(SOFT_MMU_BRK_CACHE_READ)));
    assert!(words_for_pc(&artifact, 0x1008).contains(&brk_word(SOFT_MMU_BRK_CACHE_WRITE)));
    assert!(words_for_pc(&artifact, 0x100c).contains(&brk_word(SOFT_MMU_BRK_SLOW_WRITE)));
    assert!(words_for_pc(&artifact, 0x100c).contains(&brk_word(SOFT_MMU_BRK_OOB_WRITE)));
    assert!(
        words_for_pc(&artifact, 0x1010).is_empty(),
        "PRFM must be a zero-word NOP in Soft-MMU mode"
    );
}

#[test]
fn x64_and_x86_hazard_and_atomic_instructions_compile_under_soft_mmu() {
    let x64_cases: &[(&str, &[u8])] = &[
        ("shl_mem_cl", &[0x48, 0xd3, 0x23]), // shl qword ptr [rbx], cl
        ("shld_mem_cl", &[0x48, 0x0f, 0xa5, 0x03]), // shld qword ptr [rbx], rax, cl
        ("rol_mem_cl", &[0x48, 0xd3, 0x03]), // rol qword ptr [rbx], cl
        ("rep_movsq", &[0xf3, 0x48, 0xa5]),  // rep movsq
        ("rep_stosb", &[0xf3, 0xaa]),        // rep stosb
        ("rep_lodsd", &[0xf3, 0xad]),        // rep lodsd
        ("call_mem", &[0xff, 0x13]),         // call qword ptr [rbx]
        ("push_mem", &[0xff, 0x33]),         // push qword ptr [rbx]
        ("pop_mem", &[0x8f, 0x03]),          // pop qword ptr [rbx]
        ("pop_rax", &[0x58]),                // pop rax
        ("leave", &[0xc9]),                  // leave
        ("ret", &[0xc3]),                    // ret
        ("lock_xadd", &[0xf0, 0x48, 0x0f, 0xc1, 0x03]), // lock xadd [rbx], rax
        ("lock_cmpxchg", &[0xf0, 0x48, 0x0f, 0xb1, 0x0b]), // lock cmpxchg [rbx], rcx
        ("lock_cmpxchg8b", &[0xf0, 0x0f, 0xc7, 0x0b]), // lock cmpxchg8b [rbx]
        ("lock_cmpxchg16b", &[0xf0, 0x48, 0x0f, 0xc7, 0x0b]), // lock cmpxchg16b [rbx]
        ("lock_bts", &[0xf0, 0x48, 0x0f, 0xab, 0x0b]), // lock bts [rbx], rcx
        ("bt_mem", &[0x48, 0x0f, 0xa3, 0x0b]), // bt [rbx], rcx
        ("fxsave", &[0x0f, 0xae, 0x03]),     // fxsave [rbx]
        ("fxrstor", &[0x0f, 0xae, 0x0b]),    // fxrstor [rbx]
        ("xsave", &[0x0f, 0xae, 0x23]),      // xsave [rbx]
        ("fld_tbyte", &[0xdb, 0x2b]),        // fld tbyte ptr [rbx]
        ("fstp_tbyte", &[0xdb, 0x3b]),       // fstp tbyte ptr [rbx]
        ("vmovaps_load", &[0xc5, 0xfc, 0x28, 0x03]), // vmovaps ymm0, [rbx]
        ("vmaskmovps", &[0xc4, 0xe2, 0x71, 0x2c, 0x03]), // vmaskmovps xmm0, xmm1, [rbx]
        ("enter_nest", &[0xc8, 0x10, 0x00, 0x03]), // enter 16, 3
    ];
    for &(name, bytes) in x64_cases {
        let src = Source::new(Isa::X64, 0x3000, bytes.to_vec()).unwrap();
        let art = Compiler::compile_with(src, x64_target(), SoftMmuMode::SingleStep)
            .unwrap_or_else(|e| panic!("x64 Soft-MMU SingleStep failed on {name}: {e}"));
        assert!(art.has_soft_mmu(), "{name} must mark has_soft_mmu");
        assert!(
            all_words(&art).contains(&ROR_X16_12),
            "{name} must emit Soft-MMU PTE lookup"
        );
        assert_all_soft_mmu_brks_are_memory_points(&art);
    }

    let x86_cases: &[(&str, &[u8])] = &[
        ("pushad", &[0x60]),                      // pushad
        ("popad", &[0x61]),                       // popad
        ("xlatb", &[0xd7]),                       // xlatb
        ("arpl_mem", &[0x63, 0x03]),              // arpl [ebx], ax
        ("mov_mem_ds", &[0x8c, 0x1b]),            // mov [ebx], ds
        ("push_ds", &[0x1e]),                     // push ds
        ("pop_ds", &[0x1f]),                      // pop ds
        ("enter_x86", &[0xc8, 0x08, 0x00, 0x02]), // enter 8, 2
    ];
    for &(name, bytes) in x86_cases {
        let src = Source::new(Isa::X86, 0x4000, bytes.to_vec()).unwrap();
        let art = Compiler::compile_with(src, x86_target(), SoftMmuMode::SingleStep)
            .unwrap_or_else(|e| panic!("x86 Soft-MMU SingleStep failed on {name}: {e}"));
        assert!(art.has_soft_mmu(), "{name} must mark has_soft_mmu");
        assert!(
            all_words(&art).contains(&ROR_X16_12),
            "{name} must emit Soft-MMU PTE lookup"
        );
        assert_all_soft_mmu_brks_are_memory_points(&art);
    }
}

#[test]
fn shc3_cached_package_exempts_soft_mmu_artifacts() {
    let src = a64_source(0x1000, &[0xf940_0020, 0xd65f_03c0]);
    let mut plan = SoftMmuPlan::default();
    plan.deopt_pcs.insert(0x1000);
    let artifact = Compiler::compile_with(src, a64_target(), SoftMmuMode::Deopt(&plan)).unwrap();
    assert!(artifact.has_soft_mmu());
    assert!(
        CachedPackage::from_compiled(artifact, Box::new([])).is_none(),
        "Soft-MMU artifacts must never be persisted to SHC3 L2 cache"
    );
}

#[test]
fn shc3_cached_package_preserves_has_a64_exclusive() {
    // ldaxr w0, [x2]; add w1, w0, #1; stxr w3, w1, [x2]; cbnz w3, -12; ret
    let excl_words = [
        0x885f_fc40u32,
        0x1100_0401,
        0x8803_7c41,
        0x35ff_ffa3,
        0xd65f_03c0,
    ];
    let excl_src = a64_source(0x1000, &excl_words);
    let excl_artifact =
        Compiler::compile_with(excl_src, a64_target(), SoftMmuMode::Direct).unwrap();
    assert!(!excl_artifact.has_soft_mmu());
    assert!(excl_artifact.has_a64_exclusive());
    let recovery = excl_artifact.encode_recovery().unwrap();
    let raw = CachedPackage::from_compiled(excl_artifact, recovery)
        .expect("Direct A64 exclusive artifact should be cacheable in SHC3")
        .to_bytes()
        .unwrap();
    let rebased_src = a64_source(0x9000, &excl_words);
    let materialized = CachedPackage::from_bytes(&raw)
        .unwrap()
        .materialize(0x9000, rebased_src, Vec::new(), a64_target())
        .unwrap();
    assert!(
        materialized.has_a64_exclusive,
        "SHC3 round-trip must preserve has_a64_exclusive"
    );

    // 非独占 A64 块保持 has_a64_exclusive == false。
    let plain_words = [0xf940_0020u32, 0xd65f_03c0];
    let plain_src = a64_source(0x1000, &plain_words);
    let plain_artifact =
        Compiler::compile_with(plain_src.clone(), a64_target(), SoftMmuMode::Direct).unwrap();
    assert!(!plain_artifact.has_a64_exclusive());
    let plain_recovery = plain_artifact.encode_recovery().unwrap();
    let plain_raw = CachedPackage::from_compiled(plain_artifact, plain_recovery)
        .unwrap()
        .to_bytes()
        .unwrap();
    let plain_mat = CachedPackage::from_bytes(&plain_raw)
        .unwrap()
        .materialize(0x1000, plain_src, Vec::new(), a64_target())
        .unwrap();
    assert!(!plain_mat.has_a64_exclusive);
}
