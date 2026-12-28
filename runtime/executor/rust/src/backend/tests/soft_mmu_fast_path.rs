//! Soft-MMU 快路径后端回归测试：块首 `PTE == 0` Fast/Slow 分流、A64 块级 `SP` 基址缓存与批量去优化 PC 收集。

use super::*;
use crate::{
    frontend::Block,
    soft_mmu::{SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE, SoftMmuMode, SoftMmuPlan},
};

const ROR_X16_12: u32 = 0x93d0_3210;
const LDR_PTE_X17: u32 = 0xf870_5a31;
const AND_X17_X16_15: u32 = 0x9240_0e11;

fn a64_target() -> Target {
    let features = A64Features::new(true, false);
    Target::new(features, features).unwrap()
}

fn a64_source(pc: u64, words: &[u32]) -> Source {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    Source::new(Isa::A64, pc, bytes).unwrap()
}

fn brk_word(imm: u16) -> u32 {
    0xd420_0000 | (u32::from(imm) << 5)
}

fn all_words(artifact: &Artifact) -> Vec<u32> {
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect()
}

fn point_words(artifact: &Artifact, point: &StatePoint) -> Vec<u32> {
    artifact.code()[point.start as usize..point.end as usize]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect()
}

fn is_nzcv_writing_word(word: u32) -> bool {
    let op = (word >> 24) & 0xff;
    matches!(op, 0x2b | 0x31 | 0x6b | 0x71 | 0xab | 0xb1 | 0xeb | 0xf1)
        || (word & 0x7f00_0000) == 0x6a00_0000
}

fn assert_all_soft_mmu_brks_are_memory_points(artifact: &Artifact) {
    for (idx, word) in all_words(artifact).into_iter().enumerate() {
        if (word & 0xffe0_001f) == 0xd420_0000 {
            let imm = ((word >> 5) & 0xffff) as u16;
            if (0x7000..=0x7005).contains(&imm) {
                let offset = (idx * 4) as u32;
                let point = artifact
                    .state_points()
                    .iter()
                    .find(|p| p.start <= offset && offset < p.end)
                    .expect("Soft-MMU BRK must be covered by a StatePoint");
                assert!(
                    point.memory,
                    "Soft-MMU BRK #{imm:#x} at offset {offset} must have memory=true"
                );
            }
        }
    }
}

#[test]
fn fast_slow_split_a64_memcpy_loop_emits_entry_guard_and_lossless_fast_body() {
    // 0x1000: ldr  x3, [x1], #8   (0xf840_8423)
    // 0x1004: str  x3, [x0], #8   (0xf800_8403)
    // 0x1008: subs x2, x2, #8     (0xf100_2042)
    // 0x100c: b.ne 0x1000         (0x54ff_ffa1)
    // 0x1010: ret                 (0xd65f_03c0)
    let words = [
        0xf840_8423u32,
        0xf800_8403,
        0xf100_2042,
        0x54ff_ffa1,
        0xd65f_03c0,
    ];
    let mut plan = SoftMmuPlan {
        allow_fast_slow_split: true,
        allow_sp_cache: true,
        ..SoftMmuPlan::default()
    };
    plan.deopt_pcs.extend([0x1000, 0x1004]);
    let split = Compiler::compile_with(
        a64_source(0x1000, &words),
        a64_target(),
        SoftMmuMode::Deopt(&plan),
    )
    .unwrap();
    let mut no_split_plan = plan.clone();
    no_split_plan.allow_fast_slow_split = false;
    let plain = Compiler::compile_with(
        a64_source(0x1000, &words),
        a64_target(),
        SoftMmuMode::Deopt(&no_split_plan),
    )
    .unwrap();

    assert!(split.has_soft_mmu());
    assert!(
        split.code().len() > plain.code().len(),
        "Fast/Slow Split must emit both Fast Body and Slow Body"
    );
    assert_all_soft_mmu_brks_are_memory_points(&split);

    // 块首守卫在首个 memory=true 点之前出现 2 次平坦 PTE 查找（x1 与 x0），且绝不改写 NZCV。
    let first_mem = split
        .state_points()
        .iter()
        .find(|p| p.memory)
        .expect("must have memory point")
        .start as usize;
    let guard_words: Vec<u32> = split.code()[..first_mem]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert_eq!(
        guard_words.iter().filter(|&&w| w == ROR_X16_12).count(),
        2,
        "memcpy Fast/Slow entry guard must check both x1 and x0 PTEs"
    );
    assert_eq!(guard_words.iter().filter(|&&w| w == LDR_PTE_X17).count(), 2);
    assert!(
        guard_words.iter().all(|&w| !is_nzcv_writing_word(w)),
        "Fast/Slow entry guard must preserve NZCV"
    );

    // 0x1000 在产物中出现两个访存区间：Fast Body（无 ROR_X16_12）与 Slow Body（含 ROR_X16_12）。
    let load_mem_points: Vec<&StatePoint> = split
        .state_points()
        .iter()
        .filter(|p| p.pc == Pc::Guest(0x1000) && p.memory)
        .collect();
    assert!(
        load_mem_points.len() >= 2,
        "0x1000 must have both Fast Body and Slow Body memory points"
    );
    let fast_load_end = load_mem_points[0].end as usize;
    let fast_load = point_words(&split, load_mem_points[0]);
    assert!(
        !fast_load.contains(&ROR_X16_12),
        "Fast Body load must be lossless native without Soft-MMU PTE lookup"
    );
    assert!(
        split
            .state_points()
            .iter()
            .filter(|p| p.pc == Pc::Guest(0x1000) && p.start as usize >= fast_load_end)
            .flat_map(|p| point_words(&split, p))
            .any(|w| w == ROR_X16_12),
        "Slow Body load must emit Soft-MMU PTE lookup"
    );
    assert!(all_words(&split).contains(&brk_word(SOFT_MMU_BRK_SLOW_READ)));
    assert!(all_words(&split).contains(&brk_word(SOFT_MMU_BRK_SLOW_WRITE)));
}

#[test]
fn fast_slow_split_handles_prefix_copy_and_x64_rep_movsq() {
    // A64: mov x3, x0 (0xaa00_03e3); ldr x4, [x1], #8; str x4, [x3], #8; subs x2, x2, #8; b.ne -12; ret
    let a64_words = [
        0xaa00_03e3u32,
        0xf840_8424,
        0xf800_8464,
        0xf100_2042,
        0x54ff_ffa1,
        0xd65f_03c0,
    ];
    let mut plan = SoftMmuPlan {
        allow_fast_slow_split: true,
        allow_sp_cache: false,
        ..SoftMmuPlan::default()
    };
    plan.deopt_pcs.extend([0x1004, 0x1008]);
    let a64_art = Compiler::compile_with(
        a64_source(0x1000, &a64_words),
        a64_target(),
        SoftMmuMode::Deopt(&plan),
    )
    .unwrap();
    let first_mem = a64_art
        .state_points()
        .iter()
        .find(|p| p.memory)
        .unwrap()
        .start as usize;
    let guard_words: Vec<u32> = a64_art.code()[..first_mem]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert_eq!(
        guard_words.iter().filter(|&&w| w == ROR_X16_12).count(),
        2,
        "prefix copy `mov x3, x0` must resolve x3 to live-in x0 and guard both x1 and x0"
    );
    assert_all_soft_mmu_brks_are_memory_points(&a64_art);

    // x64: mov rax, rdi (48 89 f8); rep movsq (f3 48 a5); ret (c3)
    let x64_bytes = [0x48u8, 0x89, 0xf8, 0xf3, 0x48, 0xa5, 0xc3];
    let mut x64_plan = SoftMmuPlan {
        allow_fast_slow_split: true,
        allow_sp_cache: false,
        ..SoftMmuPlan::default()
    };
    x64_plan.deopt_pcs.insert(0x2003);
    let x64_art = Compiler::compile_with(
        Source::new(Isa::X64, 0x2000, x64_bytes.as_slice()).unwrap(),
        x64_target(),
        SoftMmuMode::Deopt(&x64_plan),
    )
    .unwrap();
    let x64_first_mem = x64_art
        .state_points()
        .iter()
        .find(|p| p.memory)
        .unwrap()
        .start as usize;
    let x64_guard: Vec<u32> = x64_art.code()[..x64_first_mem]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert_eq!(
        x64_guard.iter().filter(|&&w| w == ROR_X16_12).count(),
        2,
        "rep movsq entry guard must check both RDI and RSI"
    );
    assert!(x64_guard.iter().all(|&w| !is_nzcv_writing_word(w)));
    assert_all_soft_mmu_brks_are_memory_points(&x64_art);
}

#[test]
fn a64_sp_cache_emits_single_entry_translate_and_single_instruction_body() {
    // 0x1000: ldr x0, [sp, #0]        (0xf940_03e0)
    // 0x1004: str x0, [sp, #8]        (0xf900_07e0)
    // 0x1008: ldp x1, x2, [sp, #16]   (0xa941_0be1)
    // 0x100c: stp x1, x2, [sp, #32]   (0xa902_0be1)
    // 0x1010: ldr q0, [sp, #48]       (0x3dc0_0fe0)
    // 0x1014: ret                     (0xd65f_03c0)
    let words = [
        0xf940_03e0u32,
        0xf900_07e0,
        0xa941_0be1,
        0xa902_0be1,
        0x3dc0_0fe0,
        0xd65f_03c0,
    ];
    let mut plan = SoftMmuPlan {
        allow_fast_slow_split: true,
        allow_sp_cache: true,
        ..SoftMmuPlan::default()
    };
    plan.deopt_pcs
        .extend([0x1000, 0x1004, 0x1008, 0x100c, 0x1010]);
    let cached = Compiler::compile_with(
        a64_source(0x1000, &words),
        a64_target(),
        SoftMmuMode::Deopt(&plan),
    )
    .unwrap();
    assert!(cached.has_soft_mmu());
    assert_all_soft_mmu_brks_are_memory_points(&cached);

    // 块首守卫：1 次平坦 PTE 查找 + 16 字节 SP 对齐检查，零 NZCV 改写。
    let first_mem = cached
        .state_points()
        .iter()
        .find(|p| p.memory)
        .unwrap()
        .start as usize;
    let entry_words: Vec<u32> = cached.code()[..first_mem]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert_eq!(
        entry_words.iter().filter(|&&w| w == ROR_X16_12).count(),
        1,
        "A64 SP Cache entry guard must perform exactly 1 PTE lookup"
    );
    assert!(
        entry_words.contains(&AND_X17_X16_15),
        "A64 SP Cache entry guard must enforce 16-byte SP alignment"
    );
    assert!(
        entry_words.iter().all(|&w| !is_nzcv_writing_word(w)),
        "A64 SP Cache entry guard must preserve NZCV"
    );

    // 快体每条 `[sp, #off]` 均退化为单条 4 字节指令（零内联 Soft-MMU 查表）；慢体走完整 Soft-MMU。
    for pc in [0x1000u64, 0x1004, 0x1008, 0x100c, 0x1010] {
        let mem_points: Vec<&StatePoint> = cached
            .state_points()
            .iter()
            .filter(|p| p.pc == Pc::Guest(pc) && p.memory)
            .collect();
        assert!(
            mem_points.len() >= 2,
            "SP-cached PC {pc:#x} must exist in both Fast SP Body and Slow Body"
        );
        let fast_words = point_words(&cached, mem_points[0]);
        assert_eq!(
            fast_words.len(),
            1,
            "Fast SP Body for {pc:#x} must emit a single native `[carrier, #off]` instruction"
        );
        // Rn 字段不能是 31 (SP) 或 16 (scratch)，必须是分配的空闲载体 GPR。
        let rn = (fast_words[0] >> 5) & 31;
        assert_ne!(rn, 31, "Fast SP Body must address cached carrier, not SP");
        assert_ne!(rn, 16, "Fast SP Body must address cached carrier, not x16");
        let fast_end = mem_points[0].end as usize;
        assert!(
            cached
                .state_points()
                .iter()
                .filter(|p| p.pc == Pc::Guest(pc) && p.start as usize >= fast_end)
                .flat_map(|p| point_words(&cached, p))
                .any(|w| w == ROR_X16_12),
            "Slow Body for {pc:#x} must retain full Soft-MMU PTE translation"
        );
    }
}

#[test]
fn a64_sp_cache_handles_prologue_epilogue_and_rejects_loop_sp_write_or_overspan() {
    // 序言 `sub sp, sp, #64` + 3 条 `[sp, #off]` + 尾声 `add sp, sp, #64` + `ret`。
    let frame_words = [
        0xd101_03ffu32, // sub sp, sp, #64
        0xf900_03e0,    // str x0, [sp, #0]
        0xf900_07e1,    // str x1, [sp, #8]
        0xf940_0be2,    // ldr x2, [sp, #16]
        0x9101_03ff,    // add sp, sp, #64
        0xd65f_03c0,    // ret
    ];
    let mut plan = SoftMmuPlan {
        allow_fast_slow_split: false,
        allow_sp_cache: true,
        ..SoftMmuPlan::default()
    };
    plan.deopt_pcs.extend([0x1004, 0x1008, 0x100c]);
    let frame_art = Compiler::compile_with(
        a64_source(0x1000, &frame_words),
        a64_target(),
        SoftMmuMode::Deopt(&plan),
    )
    .unwrap();
    let first_mem = frame_art.state_points().iter().find(|p| p.memory).unwrap();
    assert_eq!(
        point_words(&frame_art, first_mem).len(),
        1,
        "prologue/epilogue constant SP adjust must still activate single-instruction SP cache"
    );

    // 循环内修改 SP：必须放弃 SP 缓存（避免载体过期）。
    let loop_sp_words = [
        0xd100_43ffu32, // 0x1000: sub sp, sp, #16
        0xf900_03e0,    // 0x1004: str x0, [sp, #0]
        0xf900_07e1,    // 0x1008: str x1, [sp, #8]
        0xf100_0421,    // 0x100c: subs x1, x1, #1
        0x54ff_ff81,    // 0x1010: b.ne 0x1000
        0xd65f_03c0,    // 0x1014: ret
    ];
    let mut loop_plan = SoftMmuPlan {
        allow_fast_slow_split: false,
        allow_sp_cache: true,
        ..SoftMmuPlan::default()
    };
    loop_plan.deopt_pcs.extend([0x1004, 0x1008]);
    let loop_art = Compiler::compile_with(
        a64_source(0x1000, &loop_sp_words),
        a64_target(),
        SoftMmuMode::Deopt(&loop_plan),
    )
    .unwrap();
    assert!(
        words_for_pc(&loop_art, 0x1004).contains(&ROR_X16_12),
        "loop modifying SP must NOT enable A64 SP Cache"
    );

    // 跨度超过 4096 字节（[sp, #0] 与 [sp, #4096]）：必须放弃 SP 缓存。
    let overspan_words = [
        0xf940_03e0u32, // ldr x0, [sp, #0]
        0xf948_03e1,    // ldr x1, [sp, #4096]
        0xd65f_03c0,    // ret
    ];
    let mut over_plan = SoftMmuPlan {
        allow_fast_slow_split: false,
        allow_sp_cache: true,
        ..SoftMmuPlan::default()
    };
    over_plan.deopt_pcs.extend([0x1000, 0x1004]);
    let over_art = Compiler::compile_with(
        a64_source(0x1000, &overspan_words),
        a64_target(),
        SoftMmuMode::Deopt(&over_plan),
    )
    .unwrap();
    assert!(
        words_for_pc(&over_art, 0x1000).contains(&ROR_X16_12),
        "SP offset span > 4096 must NOT enable A64 SP Cache"
    );
}

#[test]
fn collect_block_sp_access_pcs_extracts_all_a64_sp_accesses_and_skips_x64() {
    let words = [
        0xd101_03ffu32, // 0x1000: sub sp, sp, #64      (non-memory)
        0xa900_7bfdu32, // 0x1004: stp x29, x30, [sp]   (SP)
        0xf940_0000u32, // 0x1008: ldr x0, [x0]         (non-SP)
        0xf900_0be0u32, // 0x100c: str x0, [sp, #16]    (SP)
        0x3dc0_0be0u32, // 0x1010: ldr q0, [sp, #32]    (SP SIMD)
        0xa8c4_7bfdu32, // 0x1014: ldp x29, x30, [sp], #64 (SP post-index)
        0xd65f_03c0u32, // 0x1018: ret
    ];
    let block = Block::linear(a64_source(0x1000, &words), a64_target().guest_a64()).unwrap();
    assert_eq!(
        collect_block_sp_access_pcs(&block),
        vec![0x1004, 0x100c, 0x1010, 0x1014]
    );

    let x64_src = Source::new(Isa::X64, 0x2000, [0x50u8, 0x58, 0xc3].as_slice()).unwrap();
    let x64_block = Block::linear(x64_src, x64_target().guest_a64()).unwrap();
    assert!(collect_block_sp_access_pcs(&x64_block).is_empty());
}
