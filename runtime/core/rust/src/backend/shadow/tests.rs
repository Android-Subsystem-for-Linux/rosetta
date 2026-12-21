use super::{machine::effect, *};
use dynasm::dynasm;
use dynasmrt::{DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};

fn assemble(build: impl FnOnce(&mut VecAssembler<Aarch64Relocation>)) -> Vec<u8> {
    let mut code = VecAssembler::new(0);
    build(&mut code);
    code.finalize().unwrap()
}

fn word(build: impl FnOnce(&mut VecAssembler<Aarch64Relocation>)) -> u32 {
    let bytes = assemble(build);
    assert_eq!(bytes.len(), 4);
    u32::from_le_bytes(bytes.try_into().unwrap())
}

/// x29 影射 RBP（GPR 5）。
fn rbp() -> Shadows {
    Shadows {
        slots: [Some((5, 29)), None, None, None],
        ..Shadows::default()
    }
}

#[test]
fn effects_report_gpr_writes_shadow_reads_and_branches() {
    let cases = [
        (
            word(|c| dynasm!(c; .arch aarch64; add x29, x27, x5)),
            1 << 29,
            0,
        ),
        (word(|c| dynasm!(c; .arch aarch64; ldr w0, [x29, 8])), 1, 1),
        (
            word(|c| dynasm!(c; .arch aarch64; ldur x7, [x30, -0x4c])),
            1 << 7,
            2,
        ),
        (word(|c| dynasm!(c; .arch aarch64; str x5, [x27, x4])), 0, 0),
        (
            word(|c| dynasm!(c; .arch aarch64; strh w3, [x29, x0, lsl 1])),
            0,
            1,
        ),
        (
            word(|c| dynasm!(c; .arch aarch64; ldrh w9, [x29, x0, lsl 1])),
            1 << 9,
            1,
        ),
        (
            word(|c| dynasm!(c; .arch aarch64; add x16, x29, x9, lsl 3)),
            1 << 16,
            1,
        ),
        (
            word(|c| dynasm!(c; .arch aarch64; ldp x0, x1, [x16], 16)),
            0x1_0003,
            0,
        ),
        (word(|c| dynasm!(c; .arch aarch64; ldr q7, [x29, 16])), 0, 1),
        (word(|c| dynasm!(c; .arch aarch64; fmov x5, d0)), 1 << 5, 0),
        (word(|c| dynasm!(c; .arch aarch64; fadd d5, d1, d2)), 0, 0),
        (
            word(|c| dynasm!(c; .arch aarch64; umov w5, v0.s[1])),
            1 << 5,
            0,
        ),
        (0xd53b_4205, 1 << 5, 0), // mrs x5, nzcv
        (0xd51b_4210, 0, 0),      // msr nzcv, x16
        (
            word(|c| dynasm!(c; .arch aarch64; casal w5, w6, [x16])),
            0b111 << 5,
            0,
        ),
        (word(|c| dynasm!(c; .arch aarch64; cmp w5, w6)), 0, 0),
        (
            word(|c| dynasm!(c; .arch aarch64; ccmp x5, x6, 0, eq)),
            0,
            0,
        ),
        (
            word(|c| dynasm!(c; .arch aarch64; movz x29, 0x1d)),
            1 << 29,
            0,
        ),
        (0x9e18_fc05, 1 << 5, 0), // fcvtzs x5, s0, #1
        (0x9e59_fc05, 1 << 5, 0), // fcvtzu x5, d0, #1
    ];
    let regs = [Some(29u8), Some(30u8)];
    for (word, writes, reads) in cases {
        let effect = effect(word, &regs);
        assert_eq!((effect.writes, effect.reads), (writes, reads), "{word:08x}");
    }
    let branch = |word: u32| {
        let effect = effect(word, &regs);
        (effect.branch, effect.falls_through)
    };
    assert_eq!(branch(0x5400_0041), (Some(8), true)); // b.ne +8
    assert_eq!(branch(0x17ff_ffff), (Some(-4), false)); // b -4
    assert_eq!(branch(0xb400_0065), (Some(12), true)); // cbz x5, +12
    assert_eq!(branch(0x3708_0045), (Some(8), true)); // tbnz w5, #1, +8
    assert_eq!(branch(0xd61f_0220), (None, false)); // br x17
    assert_eq!(effect(0x1000_0050, &regs).address, Some(8)); // adr x16, +8
}

#[test]
fn verification_requires_every_use_to_follow_a_load_on_all_paths() {
    let prologue =
        |c: &mut VecAssembler<Aarch64Relocation>| dynasm!(c; .arch aarch64; add x29, x27, x5);
    let loaded = assemble(|c| {
        prologue(c);
        dynasm!(c; .arch aarch64; ldr w0, [x29, 8]; br x17);
    });
    assert!(rbp().verify(&loaded, &[0]));
    // 第二个入口没有装入影子。
    assert!(!rbp().verify(&loaded, &[0, 4]));
    let missing = assemble(|c| dynasm!(c; .arch aarch64; ldr w0, [x29, 8]; br x17));
    assert!(!rbp().verify(&missing, &[0]));
    let stale = assemble(|c| {
        prologue(c);
        dynasm!(c; .arch aarch64; mov x5, x0; ldr w0, [x29, 8]; br x17);
    });
    assert!(!rbp().verify(&stale, &[0]));
    let refreshed = assemble(|c| {
        prologue(c);
        dynasm!(c; .arch aarch64; mov x5, x0);
        prologue(c);
        dynasm!(c; .arch aarch64; ldr w0, [x29, 8]; br x17);
    });
    assert!(rbp().verify(&refreshed, &[0]));
    // 一条路径改写基址后直接汇合，另一条保持：汇合点不再有效。
    let merged = assemble(|c| {
        prologue(c);
        let join = c.new_dynamic_label();
        dynasm!(c; .arch aarch64; cbz x1, =>join; mov x5, x0; =>join; ldr w0, [x29, 8]; br x17);
    });
    assert!(!rbp().verify(&merged, &[0]));
    // 只影射 x29 时读取已登记的第二个影子寄存器 x30 不合法。
    let rbp_with_unused_second = Shadows {
        slots: [Some((5, 29)), None, None, None],
        ..Shadows::default()
    };
    let other = assemble(|c| {
        prologue(c);
        dynasm!(c; .arch aarch64; ldr w0, [x29, 8]; br x17);
    });
    assert!(rbp_with_unused_second.verify(&other, &[0]));
    // 任意自定义 A64 影子载体（如 x20 影射 x0）同样校验必达。
    let a64_shadow = Shadows {
        slots: [Some((0, 20)), None, None, None],
        ..Shadows::default()
    };
    let a64_ok = assemble(|c| {
        dynasm!(c; .arch aarch64; add x20, x27, x0; ldr w1, [x20, 16]; br x17);
    });
    let a64_stale = assemble(|c| {
        dynasm!(c; .arch aarch64; add x20, x27, x0; mov x0, x1; ldr w1, [x20, 16]; br x17);
    });
    assert!(a64_shadow.verify(&a64_ok, &[0]));
    assert!(!a64_shadow.verify(&a64_stale, &[0]));
}

#[test]
fn a64_loop_allocates_free_gpr_shadow_and_saves_carrier() {
    use crate::target::{A64Features, Target};
    // 0x1000: LDR X1,[X0,#8]; LDR X2,[X0,#16]; ADD X3,X1,X2; SUBS X4,X4,#1; B.NE 0x1000; RET
    let bytes: Vec<u8> = [
        0xf940_0401u32,
        0xf940_0802,
        0x8b02_0023,
        0xf100_0484,
        0x54ff_ff81,
        0xd65f_03c0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let features = A64Features::new(false, false);
    let emitted = compile_words(
        Isa::A64,
        0x1000,
        &bytes,
        Target::new(features, features).unwrap(),
    );
    // 首个未使用 GPR 为 X5：入口保存 X5、循环内零 ADD X16, X27, X0、两次访存改用 [X5, #8/#16]。
    assert!(emitted.contains(&0x8b00_0365), "{emitted:08x?}");
    assert!(!emitted.contains(&0x8b00_0370), "{emitted:08x?}");
    assert!(emitted.contains(&0xf940_04a1), "{emitted:08x?}"); // LDR X1, [X5, #8]
    assert!(emitted.contains(&0xf940_08a2), "{emitted:08x?}"); // LDR X2, [X5, #16]
    let str_x5_frame = 0xf900_0385 | ((crate::state::Frame::register_offset(5) / 8) << 10);
    let ldr_x5_frame = 0xf940_0385 | ((crate::state::Frame::register_offset(5) / 8) << 10);
    assert!(emitted.contains(&str_x5_frame), "{emitted:08x?}");
    assert!(emitted.contains(&ldr_x5_frame), "{emitted:08x?}");
}

#[test]
fn x64_four_slot_shadows_use_x25_x26_and_respect_clobbers() {
    use crate::target::{A64Features, Target, X64AddressWidth};
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);

    // 4 个不改写基址（RDI/RSI/RDX/R8）在循环内各访存两次，零 x25/x26 破坏指令。
    let loop4: [u8; 32] = [
        0x8b, 0x47, 0x08, 0x8b, 0x47, 0x10, 0x8b, 0x46, 0x08, 0x8b, 0x46, 0x10, 0x8b, 0x42, 0x08,
        0x8b, 0x42, 0x10, 0x41, 0x8b, 0x40, 0x08, 0x41, 0x8b, 0x40, 0x10, 0xff, 0xc9, 0x75, 0xe2,
        0x31, 0xc0,
    ];
    let emitted = compile_words(Isa::X64, 0x1000, &loop4, target);
    for carrier in [29u32, 30, 25, 26] {
        assert!(
            emitted.iter().any(|&w| is_carrier_load(w, carrier)),
            "missing shadow load for x{carrier}: {emitted:08x?}"
        );
    }

    // 含 `div r9d`（破坏 x25/x26）的循环：x29/x30 仍装入且跨过 div，但 R8 不跨 div 占 x25/x26。
    let mixed: [u8; 30] = [
        0x8b, 0x47, 0x08, 0x8b, 0x46, 0x08, 0x8b, 0x42, 0x08, 0x41, 0x8b, 0x40, 0x08, 0x41, 0xf7,
        0xf1, 0x8b, 0x47, 0x10, 0x8b, 0x46, 0x10, 0x41, 0x8b, 0x40, 0x10, 0x75, 0xe4, 0x31, 0xc0,
    ];
    let mixed_words = compile_words(Isa::X64, 0x1000, &mixed, target);
    for carrier in [29u32, 30] {
        assert!(
            mixed_words.iter().any(|&w| is_carrier_load(w, carrier)),
            "x{carrier} should remain shadowed across div: {mixed_words:08x?}"
        );
    }

    // Shadows::verify 对共享槽精确校验记录读点，不误拒合法暂存读。
    let shared_ok = Shadows {
        slots: [Some((5, 29)), Some((6, 30)), Some((8, 25)), None],
        shared_mask: 1 << 2,
        shared_reads: vec![(1, 1 << 2)],
        ..Shadows::default()
    };
    let ok_code = assemble(|c| {
        dynasm!(c; .arch aarch64;
            add x25, x27, x8;       // word 0: load shadow 2
            ldr w0, [x25, 8];       // word 1: recorded shadow read (valid!)
            mov x25, x1;            // word 2: legitimate scratch write
            add x0, x0, x25;        // word 3: legitimate scratch read (not in shared_reads)
            br x17
        );
    });
    assert!(shared_ok.verify(&ok_code, &[0]));
    let shared_stale = Shadows {
        shared_reads: vec![(3, 1 << 2)],
        ..shared_ok
    };
    assert!(!shared_stale.verify(&ok_code, &[0]));
}

fn compile_words(isa: Isa, entry: u64, bytes: &[u8], target: crate::target::Target) -> Vec<u32> {
    use crate::{backend::Compiler, frontend::Block, source::Source};
    let source = Source::new(isa, entry, bytes).unwrap();
    let block = Block::linear(source, target.guest_a64()).unwrap();
    let artifact = Compiler::compile_block(block, target).unwrap();
    artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect()
}

/// 找出循环主回边（目标最靠前的条件向后分支）的 `(branch_word_idx, loop_head_word_idx)`。
fn backward_branch_span(words: &[u32]) -> (usize, usize) {
    words
        .iter()
        .enumerate()
        .filter_map(|(idx, &w)| {
            let eff = effect(w, &[]);
            (eff.falls_through && eff.branch.is_some_and(|offset| offset < 0)).then(|| {
                let head = (idx as isize + (eff.branch.unwrap() / 4) as isize) as usize;
                (idx, head)
            })
        })
        .min_by_key(|&(_, head)| head)
        .expect("missing conditional backward loop branch")
}

fn is_carrier_load(word: u32, carrier: u32) -> bool {
    (word & 0xffe0_ffff) == (0x8b00_0360 | carrier)
}

fn assert_hoisted_carriers(words: &[u32], hoisted: &[u32], absent: &[u32]) {
    let (branch, head) = backward_branch_span(words);
    for &carrier in hoisted {
        assert_eq!(
            words[..head]
                .iter()
                .filter(|&&w| is_carrier_load(w, carrier))
                .count(),
            1,
            "x{carrier} should hoist once before loop: {words:08x?}"
        );
        assert!(
            !words[head..=branch]
                .iter()
                .any(|&w| is_carrier_load(w, carrier)),
            "x{carrier} must not reload inside loop: {words:08x?}"
        );
    }
    for &carrier in absent {
        assert!(
            !words.iter().any(|&w| is_carrier_load(w, carrier)),
            "x{carrier} must not be allocated: {words:08x?}"
        );
    }
}

#[test]
fn single_use_natural_loop_hoists_shadow_to_preheader_for_a64_and_x64() {
    use crate::target::{A64Features, Target, X64AddressWidth};
    let features = A64Features::new(false, false);

    // A64：h-1 更新基址 X0，h 为单次访存自然循环头（无提升时得分 0 < A64_MIN_SCORE=8）。
    // 0x1000: ADD  X0, X0, #64      (h-1 写 X0)
    // 0x1004: LDR  X1, [X0, #8]     (h=1 循环头，仅一次访存)
    // 0x1008: ADD  X2, X2, X1
    // 0x100c: SUBS X4, X4, #1
    // 0x1010: B.NE 0x1004
    // 0x1014: RET
    let a64_src: Vec<u8> = [
        0x9101_0000u32,
        0xf940_0401,
        0x8b01_0042,
        0xf100_0484,
        0x54ff_ffa1,
        0xd65f_03c0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let a64_words = compile_words(
        Isa::A64,
        0x1000,
        &a64_src,
        Target::new(features, features).unwrap(),
    );
    let (branch_idx, head_idx) = backward_branch_span(&a64_words);
    let write_x0 = a64_words
        .iter()
        .position(|&w| w == 0x9101_0000)
        .expect("missing ADD X0, X0, #64");
    let add_x3_x27_x0 = 0x8b00_0363u32;
    let hoist_positions: Vec<usize> = a64_words[..head_idx]
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| (w == add_x3_x27_x0).then_some(i))
        .collect();
    assert_eq!(hoist_positions.len(), 1, "{a64_words:08x?}");
    assert!(
        write_x0 < hoist_positions[0] && hoist_positions[0] < head_idx,
        "hoist must run after h-1 writes X0 and before loop label: write={write_x0}, hoist={}, head={head_idx}",
        hoist_positions[0]
    );
    assert!(
        !a64_words[head_idx..=branch_idx].contains(&add_x3_x27_x0),
        "loop body must not reload hoisted shadow: {a64_words:08x?}"
    );
    assert!(
        a64_words[head_idx..=branch_idx].contains(&0xf940_0461),
        "loop body must read via [X3, #8]: {a64_words:08x?}"
    );

    // x64：h-1 更新 RBX，h 为单次访存自然循环头。
    // 0x1000: add rbx, 0x40
    // 0x1004: add eax, [rbx+8]
    // 0x1007: sub ecx, 1
    // 0x100a: jne 0x1004
    // 0x100c: xor eax, eax
    let x64_target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let x64_src: [u8; 14] = [
        0x48, 0x83, 0xc3, 0x40, 0x03, 0x43, 0x08, 0x83, 0xe9, 0x01, 0x75, 0xf8, 0x31, 0xc0,
    ];
    let x64_words = compile_words(Isa::X64, 0x1000, &x64_src, x64_target);
    let (x_branch, x_head) = backward_branch_span(&x64_words);
    let add_x29_x27_x3 = 0x8b03_037du32;
    let write_rbx = x64_words[..x_head]
        .iter()
        .position(|&w| effect(w, &[]).writes & (1 << 3) != 0)
        .expect("missing RBX write before loop");
    let x_hoist: Vec<usize> = x64_words[..x_head]
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| (w == add_x29_x27_x3).then_some(i))
        .collect();
    assert_eq!(x_hoist.len(), 1, "{x64_words:08x?}");
    assert!(write_rbx < x_hoist[0] && x_hoist[0] < x_head);
    assert!(!x64_words[x_head..=x_branch].contains(&add_x29_x27_x3));
    assert!(
        x64_words[x_head..=x_branch]
            .iter()
            .any(|&w| w & 0x0a00_0000 == 0x0800_0000 && ((w >> 5) & 31) == 29),
        "loop body must use x29 shadow: {x64_words:08x?}"
    );
}

#[test]
fn multi_entry_and_external_entry_loop_headers_do_not_hoist() {
    use crate::{
        backend::aliases::Aliases,
        frontend::Block,
        source::Source,
        target::{A64Features, Target, X64AddressWidth},
    };
    let features = A64Features::new(false, false);
    let x64_target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);

    // 1. 外部条件分支直接跳到循环头 0x1008（绕过 h-1=0x1004）：不得在 0x1008 标签前提升。
    // 0x1000: test esi, esi; jz 0x1008; add rbx, 0x40;
    // 0x1008: mov eax, [rbx+8]; mov edx, [rbx+16]; sub ecx, 1; jne 0x1008; xor eax, eax
    let multi_head: [u8; 21] = [
        0x85, 0xf6, 0x74, 0x04, 0x48, 0x83, 0xc3, 0x40, 0x8b, 0x43, 0x08, 0x8b, 0x53, 0x10, 0x83,
        0xe9, 0x01, 0x75, 0xf5, 0x31, 0xc0,
    ];
    let words = compile_words(Isa::X64, 0x1000, &multi_head, x64_target);
    let (branch_idx, head_idx) = backward_branch_span(&words);
    let add_x29_x27_x3 = 0x8b03_037du32;
    assert!(
        !words[..head_idx].contains(&add_x29_x27_x3),
        "multi-entry header must not hoist before label: {words:08x?}"
    );
    assert!(
        words[head_idx..=branch_idx].contains(&add_x29_x27_x3),
        "multi-entry header must load inside loop: {words:08x?}"
    );

    // 2. 外部跳转进入循环体中部 0x100c（不可约多入口）：不得提升。
    let mid_entry: [u8; 19] = [
        0x85, 0xf6, 0x74, 0x08, 0x90, 0x8b, 0x43, 0x08, 0x03, 0x43, 0x10, 0x90, 0x83, 0xe9, 0x01,
        0x75, 0xf4, 0x31, 0xc0,
    ];
    let mid_words = compile_words(Isa::X64, 0x1000, &mid_entry, x64_target);
    let (mid_branch, mid_head) = backward_branch_span(&mid_words);
    assert!(!mid_words[..mid_head].contains(&add_x29_x27_x3));
    assert!(mid_words[mid_head..=mid_branch].contains(&add_x29_x27_x3));

    // 3. h-1 自身同时分支到 h 并落空到 h（A64 CBZ X1, +4）：分支会越过提升代码，不得提升。
    let branch_to_next: Vec<u8> = [
        0xb400_0021u32, // cbz x1, 0x1004
        0xf940_0402,    // ldr x2, [x0, #8]
        0xf100_0484,    // subs x4, x4, #1
        0x54ff_ffc1,    // b.ne 0x1004
        0xd65f_03c0,    // ret
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let bnext_words = compile_words(
        Isa::A64,
        0x1000,
        &branch_to_next,
        Target::new(features, features).unwrap(),
    );
    assert!(
        !bnext_words
            .iter()
            .any(|&w| (w & 0xffe0_ffe0) == 0x8b00_0360 && (w & 31) != 16),
        "branch-to-next preheader must not hoist single-use A64 loop: {bnext_words:08x?}"
    );

    // 4. 外部入口 entries 包含循环头 PC（h > 0）：Shadows::plan 不得计划提升。
    let single_x64: [u8; 14] = [
        0x48, 0x83, 0xc3, 0x40, 0x03, 0x43, 0x08, 0x83, 0xe9, 0x01, 0x75, 0xf8, 0x31, 0xc0,
    ];
    let block = Block::linear(
        Source::new(Isa::X64, 0x1000, single_x64.as_slice()).unwrap(),
        features,
    )
    .unwrap();
    let (_, _, instructions, _, continuations) = block.into_parts();
    let targets = BTreeSet::from([0x1004u64]);
    let plan = Shadows::plan(
        Isa::X64,
        &instructions,
        &[0x1000, 0x1004],
        &targets,
        &continuations,
        &Aliases::default(),
        &[],
        &[],
        x64_target,
        true,
    );
    assert!(plan.hoist.iter().all(|&mask| mask == 0), "{plan:?}");
}

#[test]
fn x64_scratch_shadows_survive_simd_fast_vector_mem_binary_and_independent_clobbers() {
    use crate::target::{A64Features, Target, X64AddressWidth};
    let features = A64Features::new(false, false);
    let fast_target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);

    // 1. 循环内含 SimdMemory(MOVSD/MOVDQU)、快速路径 Vector(ADDSD/MULSD/PXOR/PADDD)
    //    与非融合内存 Binary(ADD eax,[r8+8]; ADD ecx,[rdx+16])：4 槽全部提升且循环内零装入。
    // 0x1000: nop (preheader h-1)
    // 0x1001: movsd xmm0,[rdi+8]; movdqu xmm1,[rsi+16]; addsd xmm0,[rdx+8]; mulsd xmm0,xmm0;
    //         pxor xmm1,xmm1; paddd xmm1,[r8+16]; add eax,[r8+8]; add ecx,[rdx+16];
    //         sub r9d,1; jne 0x1001; xor eax,eax
    let simd_loop: [u8; 45] = [
        0x90, 0xf2, 0x0f, 0x10, 0x47, 0x08, 0xf3, 0x0f, 0x6f, 0x4e, 0x10, 0xf2, 0x0f, 0x58, 0x42,
        0x08, 0xf2, 0x0f, 0x59, 0xc0, 0x66, 0x0f, 0xef, 0xc9, 0x66, 0x41, 0x0f, 0xfe, 0x48, 0x10,
        0x41, 0x03, 0x40, 0x08, 0x03, 0x4a, 0x10, 0x41, 0x83, 0xe9, 0x01, 0x75, 0xd6, 0x31, 0xc0,
    ];
    let simd_words = compile_words(Isa::X64, 0x1000, &simd_loop, fast_target);
    assert_hoisted_carriers(&simd_words, &[29, 30, 25, 26], &[]);

    // 2. 活标志非融合 INC + ADC 仅破坏 x26、保留 x25：第 3 基址仍提升进 x25，x26 不分配。
    let x26_clobber: [u8; 29] = [
        0x90, 0x8b, 0x47, 0x08, 0x8b, 0x4e, 0x08, 0x8b, 0x53, 0x08, 0x41, 0xff, 0xc2, 0x41, 0x83,
        0xd2, 0x00, 0x45, 0x8b, 0x41, 0x08, 0x41, 0x83, 0xeb, 0x01, 0x75, 0xe6, 0x31, 0xc0,
    ];
    let x26_words = compile_words(Isa::X64, 0x1000, &x26_clobber, fast_target);
    assert_hoisted_carriers(&x26_words, &[29, 30, 25], &[26]);

    // 3. BT 仅破坏 x25、保留 x26：第 3 基址仍提升进 x26，x25 不分配。
    let x25_clobber: [u8; 27] = [
        0x90, 0x8b, 0x47, 0x08, 0x8b, 0x4e, 0x08, 0x8b, 0x53, 0x08, 0x41, 0x0f, 0xba, 0xe2, 0x03,
        0x45, 0x8b, 0x41, 0x08, 0x41, 0x83, 0xeb, 0x01, 0x75, 0xe8, 0x31, 0xc0,
    ];
    let x25_words = compile_words(Isa::X64, 0x1000, &x25_clobber, fast_target);
    assert_hoisted_carriers(&x25_words, &[29, 30, 26], &[25]);

    // 4. fast_nan=false 时 MINPD 破坏 x25/x26，不得跨它保留；fast_nan=true 时 4 槽全部提升。
    let minpd_loop: [u8; 28] = [
        0x90, 0xf2, 0x0f, 0x10, 0x47, 0x08, 0xf2, 0x0f, 0x10, 0x4e, 0x08, 0xf2, 0x0f, 0x10, 0x52,
        0x08, 0x66, 0x41, 0x0f, 0x5d, 0x40, 0x10, 0x41, 0x83, 0xe9, 0x01, 0x75, 0xe5,
    ];
    let fast_min = compile_words(Isa::X64, 0x1000, &minpd_loop, fast_target);
    assert_hoisted_carriers(&fast_min, &[29, 30, 25, 26], &[]);
    let slow_min = compile_words(
        Isa::X64,
        0x1000,
        &minpd_loop,
        fast_target.with_x64_fast_nan(false),
    );
    assert_hoisted_carriers(&slow_min, &[29, 30], &[25, 26]);
}

#[test]
fn x64_shadow_whitelist_respects_ucomisd_pmovmskb_and_mmx_store() {
    use crate::target::{A64Features, Target, X64AddressWidth};
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);

    // 1. 非融合 UCOMISD 写 x25（不写 x26）：保留 x29/x30/x26，不得把第 4 基址放进 x25。
    // 0x1000: nop
    // 0x1001: mov eax,[rdi+8]; mov ecx,[rsi+8]; mov edx,[rbx+8]; ucomisd xmm0,xmm1;
    //         mov r8d,[r9+8]; sub r11d,1; jne 0x1001; xor eax,eax
    let ucomisd_loop: [u8; 27] = [
        0x90, 0x8b, 0x47, 0x08, 0x8b, 0x4e, 0x08, 0x8b, 0x53, 0x08, 0x66, 0x0f, 0x2e, 0xc1, 0x45,
        0x8b, 0x41, 0x08, 0x41, 0x83, 0xeb, 0x01, 0x75, 0xe9, 0x31, 0xc0, 0xc3,
    ];
    let ucomisd_words = compile_words(Isa::X64, 0x1000, &ucomisd_loop, target);
    assert_hoisted_carriers(&ucomisd_words, &[29, 30, 26], &[25]);

    // 2. 128 位 PMOVMSKB 写 w26（保留 x25），256 位 VPMOVMSKB 同时写 w25/w26。
    // 0x1000: nop
    // 0x1001: mov eax,[rdi+8]; mov ecx,[rsi+8]; mov edx,[rbx+8]; pmovmskb r10d,xmm0;
    //         mov r8d,[r9+8]; sub r11d,1; jne 0x1001; ret
    let pmovmskb128_loop: [u8; 26] = [
        0x90, 0x8b, 0x47, 0x08, 0x8b, 0x4e, 0x08, 0x8b, 0x53, 0x08, 0x66, 0x44, 0x0f, 0xd7, 0xd0,
        0x45, 0x8b, 0x41, 0x08, 0x41, 0x83, 0xeb, 0x01, 0x75, 0xe8, 0xc3,
    ];
    let mask128_words = compile_words(Isa::X64, 0x1000, &pmovmskb128_loop, target);
    assert_hoisted_carriers(&mask128_words, &[29, 30, 25], &[26]);

    // vpmovmskb r10d, ymm0 (c5 7d d7 d0)
    let pmovmskb256_loop: [u8; 25] = [
        0x90, 0x8b, 0x47, 0x08, 0x8b, 0x4e, 0x08, 0x8b, 0x53, 0x08, 0xc5, 0x7d, 0xd7, 0xd0, 0x45,
        0x8b, 0x41, 0x08, 0x41, 0x83, 0xeb, 0x01, 0x75, 0xe9, 0xc3,
    ];
    let mask256_words = compile_words(Isa::X64, 0x1000, &pmovmskb256_loop, target);
    assert_hoisted_carriers(&mask256_words, &[29, 30], &[25, 26]);

    // 3. MOVQ rdi, mm0 (48 0f 7e c7) 改写 RDI：不得把 RDI 提升跨过它，但未改写的 RSI 仍应提升进 x29。
    // 0x1000: nop
    // 0x1001: mov eax,[rdi+8]; mov ecx,[rsi+8]; movq rdi,mm0; mov edx,[rdi+16];
    //         sub r11d,1; jne 0x1001; ret
    let mmx_store_loop: [u8; 22] = [
        0x90, 0x8b, 0x47, 0x08, 0x8b, 0x4e, 0x08, 0x48, 0x0f, 0x7e, 0xc7, 0x8b, 0x57, 0x10, 0x41,
        0x83, 0xeb, 0x01, 0x75, 0xed, 0xc3, 0x90,
    ];
    let mmx_words = compile_words(Isa::X64, 0x1000, &mmx_store_loop, target);
    // 仅 RSI 被提升进 x29（不触发 verify 全量回退），RDI 不被提升。
    assert_hoisted_carriers(&mmx_words, &[29], &[30, 25, 26]);
}
