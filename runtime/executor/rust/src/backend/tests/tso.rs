//! x64/x86 分级 TSO 强序发射、LRCPC1/2/3 编码、Half-Barrier 降级、基址影子与目标特性校验测试。

use super::*;
use crate::{
    backend::{
        memory::{
            DMB_ISH, DMB_ISHLD, encode_ldapr, encode_ldapur, encode_simd_ldapur, encode_simd_stlur,
            encode_stlr, encode_stlur,
        },
        shadow::machine::effect,
    },
    target::{TargetError, X64TsoMode},
};
use std::collections::BTreeSet;

fn target_with(lrcpc: bool, lrcpc2: bool, lrcpc3: bool, tso: X64TsoMode) -> Target {
    let features = A64Features::new(false, false)
        .with_crc(true)
        .with_lrcpc(lrcpc, lrcpc2, lrcpc3);
    Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48)
        .with_x64_tso(tso)
}

fn compile_x64(bytes: &[u8], target: Target, unaligned: Option<&BTreeSet<u64>>) -> Artifact {
    Compiler::compile_with_tso(
        Source::new(Isa::X64, 0x1000, bytes.to_vec()).unwrap(),
        target,
        SoftMmuMode::Direct,
        unaligned,
    )
    .unwrap()
}

fn is_ldapur(w: u32) -> bool {
    (w & 0x3f20_0c00) == 0x1900_0000 && ((w >> 22) & 3) != 0
}

fn is_stlur(w: u32) -> bool {
    (w & 0x3f20_0c00) == 0x1900_0000 && ((w >> 22) & 3) == 0
}

fn is_ldapr(w: u32) -> bool {
    (w & 0x3fff_fc00) == 0x38bf_c000
}

fn is_stlr(w: u32) -> bool {
    (w & 0x3fff_fc00) == 0x089f_fc00
}

fn is_simd_ldapur(w: u32) -> bool {
    (w & 0x3f20_0c00) == 0x1d00_0800 && (((w >> 22) & 1) == 1)
}

fn is_simd_stlur(w: u32) -> bool {
    (w & 0x3f20_0c00) == 0x1d00_0800 && (((w >> 22) & 1) == 0)
}

#[test]
fn tso_scalar_load_store_modes_and_unaligned_downgrade() {
    // 0x1000: mov rax, [rbx - 16]           (4B)
    // 0x1004: movsxd rcx, dword ptr [rbx+8] (4B)
    // 0x1008: mov [rbx - 16], rax           (4B)
    // 0x100c: ret                           (1B)
    let code: &[u8] = &[
        0x48, 0x8b, 0x43, 0xf0, // mov rax, [rbx - 16]
        0x48, 0x63, 0x4b, 0x08, // movsxd rcx, dword ptr [rbx + 8]
        0x48, 0x89, 0x43, 0xf0, // mov [rbx - 16], rax
        0xc3,
    ];

    // 1. Relaxed：全普通访存，无任何有序指令或 DMB。
    let relaxed = compile_x64(
        code,
        target_with(true, true, true, X64TsoMode::Relaxed),
        None,
    );
    for pc in [0x1000, 0x1004, 0x1008] {
        let words = words_for_pc(&relaxed, pc);
        assert!(
            words.iter().all(|&w| !is_ldapur(w)
                && !is_stlur(w)
                && !is_ldapr(w)
                && !is_stlr(w)
                && w != DMB_ISH
                && w != DMB_ISHLD),
            "Relaxed pc={pc:#x} emitted ordered word: {words:08x?}"
        );
    }

    // 2. StoreRelease + LRCPC2：Load 保持普通，Store 使用 STLUR(simm9=-16)。
    let sr = compile_x64(
        code,
        target_with(true, true, false, X64TsoMode::StoreRelease),
        None,
    );
    assert!(
        words_for_pc(&sr, 0x1000)
            .iter()
            .all(|&w| !is_ldapur(w) && w != DMB_ISHLD)
    );
    assert!(
        words_for_pc(&sr, 0x1004)
            .iter()
            .all(|&w| !is_ldapur(w) && w != DMB_ISHLD)
    );
    let sr_store = words_for_pc(&sr, 0x1008);
    assert!(
        sr_store
            .iter()
            .any(|&w| w == encode_stlur(Width::Double, -16, 0, ((w >> 5) & 31) as u8)),
        "StoreRelease+LRCPC2 store should emit STLUR -16: {sr_store:08x?}"
    );

    // 3. ScalarTso + LRCPC2：零扩展/符扩 Load 均走 LDAPUR，Store 走 STLUR。
    let tso2 = compile_x64(
        code,
        target_with(true, true, false, X64TsoMode::ScalarTso),
        None,
    );
    assert!(words_for_pc(&tso2, 0x1000).iter().any(|&w| is_ldapur(w)));
    assert!(
        words_for_pc(&tso2, 0x1004)
            .iter()
            .any(|&w| w == encode_ldapur(Width::Word, 2, 8, 1, ((w >> 5) & 31) as u8)),
        "movsxd under LRCPC2 should emit LDAPURSW x1, [rn, #8]"
    );
    assert!(words_for_pc(&tso2, 0x1008).iter().any(|&w| is_stlur(w)));

    // 4. ScalarTso + 仅 LRCPC1：无符号 Load 用 LDAPR，有符号 Load 强制经 w17 + SXTW x17, w17，Store 用 STLR。
    let tso1 = compile_x64(
        code,
        target_with(true, false, false, X64TsoMode::ScalarTso),
        None,
    );
    assert!(words_for_pc(&tso1, 0x1000).iter().any(|&w| is_ldapr(w)));
    let sext_words = words_for_pc(&tso1, 0x1004);
    const SXTW_X17_W17: u32 = 0x9340_7e31;
    assert!(
        sext_words.contains(&encode_ldapr(Width::Word, 17, 16)),
        "LRCPC1 signed load must load into scratch w17: {sext_words:08x?}"
    );
    assert!(
        sext_words.contains(&SXTW_X17_W17),
        "LRCPC1 signed load must sign-extend w17 before commit: {sext_words:08x?}"
    );
    assert!(words_for_pc(&tso1, 0x1008).iter().any(|&w| is_stlr(w)));

    // 5. ScalarTso + 无 LRCPC：Load 降级 LDR + DMB ISHLD；Store 仍使用 ARMv8.0 STLR。
    let tso0 = compile_x64(
        code,
        target_with(false, false, false, X64TsoMode::ScalarTso),
        None,
    );
    // DMB ISHLD 紧随 memory_checkpoint(next_pc) 发射，故查整个产物中 DMB ISHLD 数量 >= 2。
    let all_tso0: Vec<u32> = tso0
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert!(
        all_tso0.iter().filter(|&&w| w == DMB_ISHLD).count() >= 2,
        "ScalarTso without LRCPC should emit Half-Barrier DMB ISHLD for both loads"
    );
    assert!(words_for_pc(&tso0, 0x1008).iter().any(|&w| is_stlr(w)));

    // 6. tso_unaligned_pcs 精准降级：仅标记 0x1008 为 Half-Barrier（DMB ISH + STUR），0x1000/0x1004 保持 LDAPUR。
    let unaligned = BTreeSet::from([0x1008u64]);
    let healed = compile_x64(
        code,
        target_with(true, true, false, X64TsoMode::ScalarTso),
        Some(&unaligned),
    );
    assert!(words_for_pc(&healed, 0x1000).iter().any(|&w| is_ldapur(w)));
    assert!(words_for_pc(&healed, 0x1004).iter().any(|&w| is_ldapur(w)));
    let healed_store = words_for_pc(&healed, 0x1008);
    assert!(
        healed_store.contains(&DMB_ISH)
            && healed_store.iter().all(|&w| !is_stlur(w) && !is_stlr(w)),
        "tso_unaligned_pcs store must downgrade to DMB ISH + plain STR/STUR: {healed_store:08x?}"
    );
}

#[test]
fn tso_alu_stack_string_simd_fx_x87_x86_and_atomic_unaligned_coverage() {
    let tso_scalar = target_with(true, true, false, X64TsoMode::ScalarTso);
    let tso_full3 = target_with(true, true, true, X64TsoMode::Full);
    let tso_full2 = target_with(true, true, false, X64TsoMode::Full);

    // 内存 ALU 源 + 标志活/死 RMW
    let alu = compile_x64(
        &[
            0x83, 0x3b, 0x00, // 0x1000: cmp dword ptr [rbx], 0
            0x48, 0x01, 0x03, // 0x1003: add [rbx], rax (flags dead before next add)
            0x48, 0x01, 0x03, // 0x1006: add [rbx], rax (flags live before ret)
            0xc3,
        ],
        tso_scalar,
        None,
    );
    assert!(words_for_pc(&alu, 0x1000).iter().any(|&w| is_ldapur(w)));
    assert!(words_for_pc(&alu, 0x1003).iter().any(|&w| is_ldapur(w)));
    assert!(words_for_pc(&alu, 0x1003).iter().any(|&w| is_stlur(w)));
    assert!(words_for_pc(&alu, 0x1006).iter().any(|&w| is_ldapur(w)));
    assert!(words_for_pc(&alu, 0x1006).iter().any(|&w| is_stlur(w)));

    // PUSH / POP / CALL / RET
    let stack = compile_x64(&[0x50, 0x58, 0xc3], tso_scalar, None);
    assert!(words_for_pc(&stack, 0x1000).iter().any(|&w| is_stlur(w)));
    assert!(words_for_pc(&stack, 0x1001).iter().any(|&w| is_ldapur(w)));
    assert!(words_for_pc(&stack, 0x1002).iter().any(|&w| is_ldapur(w)));
    let call = compile_x64(&[0xff, 0xd1], tso_scalar, None);
    assert!(words_for_pc(&call, 0x1000).iter().any(|&w| is_stlur(w)));

    // REP STOSB：ScalarTso 仅在宽循环入口发一次 DMB ISH；Full+LRCPC3 逐 16B 用 STLUR Q16；Full+无 LRCPC3 发 DMB ISH + STR Q16。
    let rep_scalar = words_for_pc(&compile_x64(&[0xf3, 0xaa, 0xc3], tso_scalar, None), 0x1000);
    assert!(rep_scalar.contains(&DMB_ISH));
    assert!(rep_scalar.iter().all(|&w| !is_simd_stlur(w)));
    let rep_full3 = words_for_pc(&compile_x64(&[0xf3, 0xaa, 0xc3], tso_full3, None), 0x1000);
    assert!(rep_full3.contains(&encode_simd_stlur(SimdWidth::Quad, 0, 16, 16)));
    let rep_full2 = words_for_pc(&compile_x64(&[0xf3, 0xaa, 0xc3], tso_full2, None), 0x1000);
    assert!(rep_full2.contains(&DMB_ISH));

    // SIMD movups + vmaskmovps：ScalarTso 保持普通；Full+LRCPC3 发 LDAPUR/STLUR Q(simm9=-16)；Full 无 LRCPC3 发 DMB。
    let simd_bytes: &[u8] = &[
        0x0f, 0x10, 0x43, 0xf0, // 0x1000: movups xmm0, [rbx - 16]
        0x0f, 0x11, 0x43, 0xf0, // 0x1004: movups [rbx - 16], xmm0
        0xc4, 0xe2, 0x71, 0x2e, 0x03, // 0x1008: vmaskmovps [rbx], xmm1, xmm0
        0xc3,
    ];
    let simd_scalar = compile_x64(simd_bytes, tso_scalar, None);
    assert!(
        words_for_pc(&simd_scalar, 0x1000)
            .iter()
            .all(|&w| !is_simd_ldapur(w))
    );
    assert!(
        words_for_pc(&simd_scalar, 0x1004)
            .iter()
            .all(|&w| !is_simd_stlur(w))
    );
    let simd_full3 = compile_x64(simd_bytes, tso_full3, None);
    assert!(
        words_for_pc(&simd_full3, 0x1000)
            .iter()
            .any(|&w| w == encode_simd_ldapur(SimdWidth::Quad, -16, 0, ((w >> 5) & 31) as u8))
    );
    assert!(
        words_for_pc(&simd_full3, 0x1004)
            .iter()
            .any(|&w| w == encode_simd_stlur(SimdWidth::Quad, -16, 0, ((w >> 5) & 31) as u8))
    );
    assert!(
        words_for_pc(&simd_full3, 0x1008).contains(&encode_simd_stlur(SimdWidth::Word, 0, 16, 16))
    );
    let simd_full2 = compile_x64(simd_bytes, tso_full2, None);
    assert!(words_for_pc(&simd_full2, 0x1004).contains(&DMB_ISH));

    // FXSAVE / FXRSTOR 与 x87 FLD/FSTP tbyte
    let fx = compile_x64(&[0x0f, 0xae, 0x03, 0x0f, 0xae, 0x0b, 0xc3], tso_full3, None);
    assert!(words_for_pc(&fx, 0x1000).iter().any(|&w| is_stlur(w)));
    assert!(words_for_pc(&fx, 0x1000).iter().any(|&w| is_simd_stlur(w)));
    assert!(words_for_pc(&fx, 0x1003).iter().any(|&w| is_ldapur(w)));
    assert!(words_for_pc(&fx, 0x1003).iter().any(|&w| is_simd_ldapur(w)));

    let x87 = compile_x64(&[0xdb, 0x2b, 0xdb, 0x3b, 0xc3], tso_scalar, None);
    assert!(words_for_pc(&x87, 0x1000).contains(&encode_ldapur(Width::Half, 1, 8, 24, 16)));
    assert!(words_for_pc(&x87, 0x1002).contains(&encode_stlur(Width::Half, 8, 24, 16)));

    // x86 PUSHAD / POPAD（LRCPC2 与 LRCPC1 两种编码）+ XLAT + ARPL
    let x86_bytes: &[u8] = &[0x60, 0x61, 0xd7, 0x63, 0x0b, 0xc3];
    let x86_lrcpc2 = Compiler::compile_with_tso(
        Source::new(Isa::X86, 0x1000, x86_bytes.to_vec()).unwrap(),
        tso_scalar,
        SoftMmuMode::Direct,
        None,
    )
    .unwrap();
    assert_eq!(
        words_for_pc(&x86_lrcpc2, 0x1000)
            .iter()
            .filter(|&&w| is_stlur(w))
            .count(),
        8
    );
    assert_eq!(
        words_for_pc(&x86_lrcpc2, 0x1001)
            .iter()
            .filter(|&&w| is_ldapur(w))
            .count(),
        7
    );
    assert!(
        words_for_pc(&x86_lrcpc2, 0x1002)
            .iter()
            .any(|&w| is_ldapur(w))
    );
    assert!(
        words_for_pc(&x86_lrcpc2, 0x1003)
            .iter()
            .any(|&w| is_ldapur(w))
    );
    assert!(
        words_for_pc(&x86_lrcpc2, 0x1003)
            .iter()
            .any(|&w| is_stlur(w))
    );

    let x86_lrcpc1 = Compiler::compile_with_tso(
        Source::new(Isa::X86, 0x1000, [0x61, 0xc3].as_slice()).unwrap(),
        target_with(true, false, false, X64TsoMode::ScalarTso),
        SoftMmuMode::Direct,
        None,
    )
    .unwrap();
    let popad_words = words_for_pc(&x86_lrcpc1, 0x1000);
    assert_eq!(popad_words.iter().filter(|&&w| is_ldapr(w)).count(), 7);
    // 槽 0 写入 w17 后，后续槽原地推进 x16（ADD x16, x16, #delta），绝不覆盖 x17。
    assert!(
        popad_words.contains(&0x9100_1210), // add x16, x16, #4
        "LRCPC1 POPAD should advance x16 in place: {popad_words:08x?}"
    );

    // 已知非对齐原子回退路径（LOCK XADD）不得发射 LDAPUR/STLUR/LDAPR/STLR。
    let locked = compile_x64(&[0xf0, 0x48, 0x0f, 0xc1, 0x03, 0xc3], tso_scalar, None);
    let xadd_words = words_for_pc(&locked, 0x1000);
    assert!(
        xadd_words
            .iter()
            .all(|&w| !is_ldapur(w) && !is_stlur(w) && !is_ldapr(w) && !is_stlr(w)),
        "atomic unaligned fallback must use plain LDR/STR under DMB ISH: {xadd_words:08x?}"
    );
}

#[test]
fn tso_shadow_machine_effects_and_base_shadow_preservation() {
    let regs = [Some(29u8), Some(30u8)];
    // STLR：不写目标寄存器，读基址 Rn 与数据 Rt 的影子。
    let stlr_eff = effect(encode_stlr(Width::Double, 0, 29), &regs);
    assert_eq!((stlr_eff.writes, stlr_eff.reads), (0, 1));
    let stlr_rt = effect(encode_stlr(Width::Double, 30, 29), &regs);
    assert_eq!((stlr_rt.writes, stlr_rt.reads), (0, 3));

    // 标量 LRCPC2 STLUR / LDAPUR（零扩展 + 符号扩展）
    let stlur_eff = effect(encode_stlur(Width::Double, -16, 0, 29), &regs);
    assert_eq!((stlur_eff.writes, stlur_eff.reads), (0, 1));
    for opc in [1u32, 2, 3] {
        let width = if opc == 1 { Width::Double } else { Width::Word };
        let eff = effect(encode_ldapur(width, opc, -8, 0, 29), &regs);
        assert_eq!((eff.writes, eff.reads), (1 << 0, 1), "opc={opc}");
    }

    // SIMD LRCPC3 STLUR / LDAPUR（B/H/S/D/Q）：不写 GPR，读基址 Rn 影子。
    for width in [
        SimdWidth::Byte,
        SimdWidth::Half,
        SimdWidth::Word,
        SimdWidth::Double,
        SimdWidth::Quad,
    ] {
        let load_eff = effect(encode_simd_ldapur(width, -16, 0, 30), &regs);
        let store_eff = effect(encode_simd_stlur(width, 16, 0, 29), &regs);
        assert_eq!((load_eff.writes, load_eff.reads), (0, 2));
        assert_eq!((store_eff.writes, store_eff.reads), (0, 1));
    }

    // 真实 x64 循环（[rbp - 8] / [rbp - 16]）：在 ScalarTso+LRCPC2 下必须保留 rbp 基址影子。
    let loop_code: &[u8] = &[
        0x48, 0x8b, 0x45, 0xf8, // mov rax, [rbp - 8]
        0x48, 0x03, 0x45, 0xf0, // add rax, [rbp - 16]
        0x48, 0x89, 0x45, 0xf8, // mov [rbp - 8], rax
        0x48, 0x83, 0xe9, 0x01, // sub rcx, 1
        0x75, 0xee, // jnz -18
        0xc3,
    ];
    let artifact = compile_x64(
        loop_code,
        target_with(true, true, true, X64TsoMode::ScalarTso),
        None,
    );
    let words: Vec<u32> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert!(
        words
            .iter()
            .any(|&w| is_ldapur(w) && matches!((w >> 5) & 31, 29 | 30)),
        "LRCPC2 loop should address base shadow directly with LDAPUR: {words:08x?}"
    );
    assert!(
        words
            .iter()
            .any(|&w| is_stlur(w) && matches!((w >> 5) & 31, 29 | 30)),
        "LRCPC2 loop should address base shadow directly with STLUR: {words:08x?}"
    );
}

#[test]
fn target_lrcpc_features_and_host_validation() {
    let base = A64Features::new(false, false);
    let l1 = base.with_lrcpc(true, false, false);
    let l2 = base.with_lrcpc(true, true, false);
    let l3 = base.with_lrcpc(true, true, true);

    assert_eq!(
        Target::new(base, l1).unwrap_err(),
        TargetError::GuestLrcpcRequiresNative
    );
    assert_eq!(
        Target::new(l1, l2).unwrap_err(),
        TargetError::GuestLrcpc2RequiresNative
    );
    assert_eq!(
        Target::new(l2, l3).unwrap_err(),
        TargetError::GuestLrcpc3RequiresNative
    );

    let t3 = Target::new(l3, base).unwrap();
    assert_eq!(
        t3.validate_host(base).unwrap_err(),
        TargetError::HostLrcpcUnavailable
    );
    assert_eq!(
        t3.validate_host(l1).unwrap_err(),
        TargetError::HostLrcpc2Unavailable
    );
    assert_eq!(
        t3.validate_host(l2).unwrap_err(),
        TargetError::HostLrcpc3Unavailable
    );
    assert!(t3.validate_host(l3).is_ok());
}
