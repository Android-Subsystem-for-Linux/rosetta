//! D5 标志融合与杂项回归：DEC/INC、TEST->CBZ、多消费者、UCOMIS、单字节写探测、STOSB 与 POPCNT。
use super::d5_vector::{compile, disasm};
use super::*;

fn blank_native() -> NativeState {
    NativeState {
        gpr: [0; 31],
        sp: 0,
        pc: 0,
        flags: 0,
        q: [[0; 16]; 32],
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    }
}

#[test]
fn dec_inc_fusion_preserves_cf_contract_and_recovers_flags() {
    let target = x64_target();

    // dec eax; jne +2; xor ecx, ecx; xor eax, eax; ret -> 融合为单条 subs w0, w0, #1 + b.ne。
    let dec_jne = compile(
        &[0xff, 0xc8, 0x75, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3],
        target,
    );
    let dec_words = words_for_pc(&dec_jne, 0x1000);
    assert_eq!(
        dec_words,
        [0x7100_0400],
        "dec eax should fuse to SUBS w0, w0, #1"
    );
    assert!(disasm(&dec_words)[0].starts_with("subs "));

    // inc rax; jl +2; xor ecx, ecx; xor eax, eax; ret -> adds x0, x0, #1。
    let inc_jl = compile(
        &[0x48, 0xff, 0xc0, 0x7c, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3],
        target,
    );
    assert_eq!(words_for_pc(&inc_jl, 0x1000), [0xb100_0400]);

    // dec eax; setne cl; xor eax, eax; ret 与 dec eax; cmovne ebx, ecx; xor eax, eax; ret。
    let dec_set = compile(&[0xff, 0xc8, 0x0f, 0x95, 0xc1, 0x31, 0xc0, 0xc3], target);
    assert_eq!(words_for_pc(&dec_set, 0x1000), [0x7100_0400]);
    let dec_cmov = compile(&[0xff, 0xc8, 0x0f, 0x45, 0xd9, 0x31, 0xc0, 0xc3], target);
    assert_eq!(words_for_pc(&dec_cmov, 0x1000), [0x7100_0400]);

    // 消费者读 CF（jb）或消费者之后 CF 仍活（adc）：拒绝融合。
    let dec_jb = compile(
        &[0xff, 0xc8, 0x72, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3],
        target,
    );
    assert_ne!(words_for_pc(&dec_jb, 0x1000), [0x7100_0400]);
    let dec_adc = compile(
        &[0xff, 0xc8, 0x75, 0x02, 0x11, 0xcb, 0x31, 0xc0, 0xc3],
        target,
    );
    assert_ne!(words_for_pc(&dec_adc, 0x1000), [0x7100_0400]);

    // 非紧邻恢复：dec eax; mov ebx, ecx; jne +2; xor ecx, ecx; xor eax, eax; ret。
    let non_adj = compile(
        &[
            0xff, 0xc8, 0x89, 0xcb, 0x75, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3,
        ],
        target,
    );
    assert_eq!(words_for_pc(&non_adj, 0x1000), [0x7100_0400]);
    let mov_point = non_adj
        .state_points()
        .iter()
        .find(|point| point.pc == Pc::Guest(0x1002))
        .expect("mov state point");
    let mut native = blank_native();
    native.gpr[0] = 0;
    let recovered = non_adj
        .recover(mov_point.start, &native, &Frame::new(Isa::X64), false)
        .unwrap();
    assert_eq!(recovered.flags & 0x40, 0x40, "ZF must be set for 1-1=0");
    native.gpr[0] = 0xffff_ffff;
    let recovered = non_adj
        .recover(mov_point.start, &native, &Frame::new(Isa::X64), false)
        .unwrap();
    assert_eq!(recovered.flags & 0xc0, 0x80, "SF=1, ZF=0 for 0-1=-1");
}

#[test]
fn test_self_zero_branch_emits_cbz_cbnz_and_multi_consumer_fuses_safely() {
    let target = x64_target();

    // test eax, eax; je +2; xor ecx, ecx; xor eax, eax; ret -> 省略 test，发射单条 cbz w0。
    let test_je = compile(
        &[0x85, 0xc0, 0x74, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3],
        target,
    );
    let je_text = disasm(&words_for_pc(&test_je, 0x1000));
    assert_eq!(je_text.len(), 1, "{je_text:?}");
    assert!(je_text[0].starts_with("cbz w0,"), "{je_text:?}");

    // test rax, rax; jne +2; xor ecx, ecx; xor eax, eax; ret -> cbnz x0。
    let test_jne = compile(
        &[0x48, 0x85, 0xc0, 0x75, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3],
        target,
    );
    let jne_text = disasm(&words_for_pc(&test_jne, 0x1000));
    assert_eq!(jne_text.len(), 1, "{jne_text:?}");
    assert!(jne_text[0].starts_with("cbnz x0,"), "{jne_text:?}");

    // 非紧邻 test eax, eax; mov ebx, ecx; je +2; xor ecx, ecx; xor eax, eax; ret。
    let non_adj = compile(
        &[
            0x85, 0xc0, 0x89, 0xcb, 0x74, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3,
        ],
        target,
    );
    assert!(words_for_pc(&non_adj, 0x1000).is_empty());
    let je_words = disasm(&words_for_pc(&non_adj, 0x1004));
    assert_eq!(je_words.len(), 1, "{je_words:?}");
    assert!(je_words[0].starts_with("cbz w0,"), "{je_words:?}");
    let mov_point = non_adj
        .state_points()
        .iter()
        .find(|point| point.pc == Pc::Guest(0x1002))
        .unwrap();
    let recovered = non_adj
        .recover(
            mov_point.start,
            &blank_native(),
            &Frame::new(Isa::X64),
            false,
        )
        .unwrap();
    assert_eq!(recovered.flags & 0x40, 0x40);

    // 多消费者 test eax, eax; js +4; je +2; xor ecx, ecx; xor eax, eax; ret -> 保留 tst。
    let multi_test = compile(
        &[
            0x85, 0xc0, 0x78, 0x04, 0x74, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3,
        ],
        target,
    );
    let tst_text = disasm(&words_for_pc(&multi_test, 0x1000));
    assert!(tst_text[0].starts_with("tst w0, w0"), "{tst_text:?}");
    assert!(disasm(&words_for_pc(&multi_test, 0x1002))[0].starts_with("b.mi "));
    assert!(disasm(&words_for_pc(&multi_test, 0x1004))[0].starts_with("b.eq "));

    // 多消费者 cmp eax, ebx; jl L1; je L2：L1 标志死时融合，仅 L1 标志活时必须拒绝。
    let dead_l1 = compile(
        &[
            0x39, 0xd8, 0x7c, 0x04, 0x74, 0x02, 0x31, 0xc0, 0x31, 0xd2, 0xc3,
        ],
        target,
    );
    assert_eq!(words_for_pc(&dead_l1, 0x1000), [0x6b03_001f]);
    // jl +6 跳到 adc ebx, ecx（live[L1]=CF）；je +2 跳到 xor edx, edx（live[L2]=0）。
    let live_l1 = compile(
        &[
            0x39, 0xd8, 0x7c, 0x06, 0x74, 0x02, 0x31, 0xc0, 0x31, 0xd2, 0x11, 0xcb, 0xc3,
        ],
        target,
    );
    assert_ne!(words_for_pc(&live_l1, 0x1000), [0x6b03_001f]);

    // 多消费者 CMOV / SET：不破坏源寄存器时融合，破坏 preserved 寄存器时拒绝。
    let multi_cmov = compile(
        &[
            0x39, 0xd8, 0x0f, 0x4c, 0xca, 0x0f, 0x4f, 0xf7, 0x31, 0xc0, 0xc3,
        ],
        target,
    );
    assert_eq!(words_for_pc(&multi_cmov, 0x1000), [0x6b03_001f]);
    let clobber_cmov = compile(
        &[
            0x39, 0xd8, 0x0f, 0x4c, 0xc2, 0x0f, 0x4f, 0xf7, 0x31, 0xc0, 0xc3,
        ],
        target,
    );
    assert_ne!(words_for_pc(&clobber_cmov, 0x1000), [0x6b03_001f]);
    let multi_set = compile(
        &[
            0x39, 0xd8, 0x0f, 0x9c, 0xc1, 0x0f, 0x9f, 0xc2, 0x31, 0xc0, 0xc3,
        ],
        target,
    );
    assert_eq!(words_for_pc(&multi_set, 0x1000), [0x6b03_001f]);
}

#[test]
fn ucomis_fusion_maps_all_eight_conditions_and_respects_fast_nan() {
    let fast = x64_target();
    let precise_nan = fast.with_x64_fast_nan(false);

    // 全部 8 种可融合 Jcc（jb/jae/jbe/ja/jp/jnp/je/jne）映射到精确 A64 条件，无 MRS/MSR。
    for (opcode, expected) in [
        (0x72u8, &["b.lt "][..]),
        (0x73, &["b.ge "][..]),
        (0x76, &["b.le "][..]),
        (0x77, &["b.gt "][..]),
        (0x7a, &["b.vs "][..]),
        (0x7b, &["b.vc "][..]),
        (0x74, &["b.eq ", "b.vs "][..]),
        (0x75, &["b.eq ", "b.vs ", "b "][..]),
    ] {
        let bytes = [
            0x66, 0x0f, 0x2e, 0xc1, opcode, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3,
        ];
        let artifact = compile(&bytes, fast);
        let text = disasm(&words_for_pc(&artifact, 0x1000));
        assert!(
            text[0].starts_with("fcmp d0, d1"),
            "op={opcode:#x}: {text:?}"
        );
        for branch in expected {
            assert!(
                text.iter().any(|line| line.starts_with(branch)),
                "op={opcode:#x} missing {branch}: {text:?}"
            );
        }
        assert!(
            !text.iter().any(|line| line.starts_with("ldr ")),
            "op={opcode:#x} should not load Frame::FLAGS: {text:?}"
        );
    }

    // VEX vucomiss + 多消费者 jp/je 共用单条 fcmp s0, s1。
    let multi = compile(
        &[
            0xc5, 0xf8, 0x2e, 0xc1, 0x7a, 0x04, 0x74, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3,
        ],
        fast,
    );
    let multi_text = disasm(&words_for_pc(&multi, 0x1000));
    assert_eq!(multi_text.len(), 4, "{multi_text:?}");
    assert!(multi_text[0].starts_with("fcmp s0, s1"), "{multi_text:?}");
    assert!(multi_text[1].starts_with("b.vs "), "{multi_text:?}");
    assert!(multi_text[2].starts_with("b.eq "), "{multi_text:?}");
    assert!(multi_text[3].starts_with("b.vs "), "{multi_text:?}");

    // SETcc/CMOVcc 支持 6 个单条件，拒绝 sete/cmove；fast_nan=false 禁用 UCOMIS 融合。
    let setp = compile(
        &[0x66, 0x0f, 0x2e, 0xc1, 0x0f, 0x9a, 0xc0, 0x31, 0xd2, 0xc3],
        fast,
    );
    let setp_text = disasm(&words_for_pc(&setp, 0x1000));
    assert!(setp_text[0].starts_with("fcmp d0, d1"), "{setp_text:?}");
    assert!(
        setp_text.iter().any(|l| l.starts_with("cset ")),
        "{setp_text:?}"
    );
    let sete = compile(
        &[0x66, 0x0f, 0x2e, 0xc1, 0x0f, 0x94, 0xc0, 0x31, 0xd2, 0xc3],
        fast,
    );
    assert!(!words_for_pc(&sete, 0x1004).is_empty());
    let no_fast = compile(
        &[
            0x66, 0x0f, 0x2e, 0xc1, 0x77, 0x02, 0x31, 0xc9, 0x31, 0xc0, 0xc3,
        ],
        precise_nan,
    );
    assert!(words_for_pc(&no_fast, 0x1000).len() > 2);
}

#[test]
fn write_probe_skips_single_byte_rep_stosb_widens_and_popcnt_uses_neon() {
    let target = x64_target();

    // 单字节写（movsb/stosb/inc byte [rbx]）不再发射跨页写探测（ldxrb/casb/eor x17, x17, x16）。
    for (name, bytes) in [
        ("movsb", &[0xa4, 0xc3][..]),
        ("stosb", &[0xaa, 0xc3][..]),
        ("inc_byte", &[0xfe, 0x03, 0xc3][..]),
    ] {
        let text = disasm(&words_for_pc(&compile(bytes, target), 0x1000));
        assert!(
            !text.iter().any(|l| {
                l.starts_with("ldxrb ") || l.starts_with("casb ") || l == "eor x17, x17, x16"
            }),
            "{name} should not emit write probe: {text:?}"
        );
    }
    // 4 字节 inc dword [rbx] 保留写探测。
    let inc4_text = disasm(&words_for_pc(&compile(&[0xff, 0x03, 0xc3], target), 0x1000));
    assert!(
        inc4_text.iter().any(|l| l.starts_with("ldxrb ")),
        "4-byte inc must keep write probe: {inc4_text:?}"
    );

    // rep stosb 发射 16B 向量快速循环（dup + str q16 + 跨页回退 strb）。
    let rep_text = disasm(&words_for_pc(&compile(&[0xf3, 0xaa, 0xc3], target), 0x1000));
    assert!(
        rep_text.iter().any(|l| l.starts_with("dup v16.16b, w23")),
        "{rep_text:?}"
    );
    assert!(
        rep_text.iter().any(|l| l.starts_with("str q16, [x16]")),
        "{rep_text:?}"
    );
    assert!(
        rep_text.iter().any(|l| l.starts_with("strb w23, [x16]")),
        "{rep_text:?}"
    );

    // popcnt（16/32/64 位，寄存器与内存）统一走 4 指令 NEON（fmov + cnt + addv + umov）。
    for (name, bytes) in [
        ("popcnt16", &[0x66, 0xf3, 0x0f, 0xb8, 0xc3, 0xc3][..]),
        ("popcnt32", &[0xf3, 0x0f, 0xb8, 0xc3, 0xc3][..]),
        ("popcnt64", &[0xf3, 0x48, 0x0f, 0xb8, 0xc3, 0xc3][..]),
        ("popcnt_mem", &[0xf3, 0x48, 0x0f, 0xb8, 0x03, 0xc3][..]),
    ] {
        let words = words_for_pc(&compile(bytes, target), 0x1000);
        let text = disasm(&words);
        assert!(words.contains(&0x9e67_0270), "{name}: {text:?}");
        assert!(words.contains(&0x0e20_5a10), "{name}: {text:?}");
        assert!(words.contains(&0x0e31_ba10), "{name}: {text:?}");
        assert!(words.contains(&0x0e01_3e15), "{name}: {text:?}");
        assert!(
            text.iter().any(|l| l.starts_with("cnt ")),
            "{name}: {text:?}"
        );
        assert!(
            text.iter().any(|l| l.starts_with("addv ")),
            "{name}: {text:?}"
        );
    }
}
