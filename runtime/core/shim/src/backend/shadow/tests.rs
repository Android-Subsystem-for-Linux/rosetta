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
    use crate::{
        backend::Compiler,
        frontend::Block,
        source::{Isa, Source},
        target::{A64Features, Target},
    };
    // 0x1000: LDR X1, [X0, #8]
    // 0x1004: LDR X2, [X0, #16]
    // 0x1008: ADD X3, X1, X2
    // 0x100c: SUBS X4, X4, #1
    // 0x1010: B.NE 0x1000
    // 0x1014: RET
    let words: [u32; 6] = [
        0xf940_0401,
        0xf940_0802,
        0x8b02_0023,
        0xf100_0484,
        0x54ff_ff81,
        0xd65f_03c0,
    ];
    let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let features = A64Features::new(false, false);
    let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
    let block = Block::linear(source, features).unwrap();
    let artifact =
        Compiler::compile_block(block, Target::new(features, features).unwrap()).unwrap();
    let emitted: Vec<u32> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // 首个未使用 GPR 为 X5：入口保存 X5、循环内零 ADD X16, X27, X0、两次访存改用 [X5, #8/#16]。
    let add_x5_x27_x0 = 0x8b00_0365u32;
    let add_x16_x27_x0 = 0x8b00_0370u32;
    assert!(emitted.contains(&add_x5_x27_x0), "{emitted:08x?}");
    assert!(!emitted.contains(&add_x16_x27_x0), "{emitted:08x?}");
    assert!(emitted.contains(&0xf940_04a1), "{emitted:08x?}"); // LDR X1, [X5, #8]
    assert!(emitted.contains(&0xf940_08a2), "{emitted:08x?}"); // LDR X2, [X5, #16]
    // 入口存 X5 到 Frame，出口从 Frame 恢复 X5。
    let str_x5_frame = 0xf900_0385 | ((crate::state::Frame::register_offset(5) / 8) << 10);
    let ldr_x5_frame = 0xf940_0385 | ((crate::state::Frame::register_offset(5) / 8) << 10);
    assert!(emitted.contains(&str_x5_frame), "{emitted:08x?}");
    assert!(emitted.contains(&ldr_x5_frame), "{emitted:08x?}");
}

#[test]
fn x64_four_slot_shadows_use_x25_x26_and_respect_clobbers() {
    use crate::{
        backend::Compiler,
        frontend::Block,
        source::{Isa, Source},
        target::{A64Features, Target, X64AddressWidth},
    };
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);

    // 4 个不改写基址（RDI/RSI/RDX/R8）在循环内各访存两次，零 x25/x26 破坏指令。
    // loop:
    //   mov eax, [rdi+8];  mov eax, [rdi+16]
    //   mov eax, [rsi+8];  mov eax, [rsi+16]
    //   mov eax, [rdx+8];  mov eax, [rdx+16]
    //   mov eax, [r8+8];   mov eax, [r8+16]
    //   dec ecx; jne loop
    let loop4: [u8; 32] = [
        0x8b, 0x47, 0x08, 0x8b, 0x47, 0x10, 0x8b, 0x46, 0x08, 0x8b, 0x46, 0x10, 0x8b, 0x42, 0x08,
        0x8b, 0x42, 0x10, 0x41, 0x8b, 0x40, 0x08, 0x41, 0x8b, 0x40, 0x10, 0xff, 0xc9, 0x75, 0xe2,
        0x31, 0xc0,
    ];
    let block = Block::linear(
        Source::new(Isa::X64, 0x1000, loop4.as_slice()).unwrap(),
        features,
    )
    .unwrap();
    let artifact = Compiler::compile_block(block, target).unwrap();
    let emitted: Vec<u32> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // 四个影子载体 x29/x30/x25/x26 都应出现 `ADD Xcarrier, X27, Xbase` 装入。
    for carrier in [29u32, 30, 25, 26] {
        assert!(
            emitted
                .iter()
                .any(|&w| (w & 0xffe0_ffff) == (0x8b00_0360 | carrier)),
            "missing shadow load for x{carrier}: {emitted:08x?}"
        );
    }

    // 含 `div r9d`（破坏 x25/x26）的循环：x29/x30 仍装入且跨过 div，但若第 3/4 基址在
    // div 前后仅各访存一次则 x25/x26 不得在未重装情况下跨 div 使用。
    let mixed: [u8; 30] = [
        0x8b, 0x47, 0x08, // mov eax, [rdi+8]
        0x8b, 0x46, 0x08, // mov eax, [rsi+8]
        0x8b, 0x42, 0x08, // mov eax, [rdx+8]
        0x41, 0x8b, 0x40, 0x08, // mov eax, [r8+8]
        0x41, 0xf7, 0xf1, // div r9d (clobbers x25/x26, writes rax/rdx)
        0x8b, 0x47, 0x10, // mov eax, [rdi+16]
        0x8b, 0x46, 0x10, // mov eax, [rsi+16]
        0x41, 0x8b, 0x40, 0x10, // mov eax, [r8+16]
        0x75, 0xe4, // jne loop (-28)
        0x31, 0xc0, // xor eax, eax
    ];
    let mixed_block = Block::linear(
        Source::new(Isa::X64, 0x1000, mixed.as_slice()).unwrap(),
        features,
    )
    .unwrap();
    let mixed_artifact = Compiler::compile_block(mixed_block, target).unwrap();
    let mixed_words: Vec<u32> = mixed_artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    // RDI/RSI 保留在 x29/x30；R8 在 div 前后各只出现一次，被 div 杀死故不分配 x25/x26。
    for carrier in [29u32, 30] {
        assert!(
            mixed_words
                .iter()
                .any(|&w| (w & 0xffe0_ffff) == (0x8b00_0360 | carrier)),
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
    // 若在 word 3 登记为影子读点，verify 必须捕捉到 x25 已被 word 2 改写而拒绝。
    let shared_stale = Shadows {
        shared_reads: vec![(3, 1 << 2)],
        ..shared_ok
    };
    assert!(!shared_stale.verify(&ok_code, &[0]));
}
