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
        bases: [Some(5), None],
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
    ];
    for (word, writes, reads) in cases {
        let effect = effect(word);
        assert_eq!((effect.writes, effect.reads), (writes, reads), "{word:08x}");
    }
    let branch = |word: u32| {
        let effect = effect(word);
        (effect.branch, effect.falls_through)
    };
    assert_eq!(branch(0x5400_0041), (Some(8), true)); // b.ne +8
    assert_eq!(branch(0x17ff_ffff), (Some(-4), false)); // b -4
    assert_eq!(branch(0xb400_0065), (Some(12), true)); // cbz x5, +12
    assert_eq!(branch(0x3708_0045), (Some(8), true)); // tbnz w5, #1, +8
    assert_eq!(branch(0xd61f_0220), (None, false)); // br x17
    assert_eq!(effect(0x1000_0050).address, Some(8)); // adr x16, +8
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
    // 只影射 x29 时读取 x30 不合法。
    let other = assemble(|c| {
        prologue(c);
        dynasm!(c; .arch aarch64; ldr w0, [x30, 8]; br x17);
    });
    assert!(!rbp().verify(&other, &[0]));
}
