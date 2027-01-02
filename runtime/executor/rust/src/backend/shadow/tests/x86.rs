use super::*;
use crate::{
    backend::memory::{encode_ldapur, encode_stlur},
    target::{A64Features, Target, X64TsoMode},
};

fn x86_lrcpc2_target() -> Target {
    let native = A64Features::new(false, false).with_lrcpc(true, true, false);
    let guest = A64Features::new(false, false);
    Target::new(native, guest)
        .unwrap()
        .with_x64_tso(X64TsoMode::ScalarTso)
}

fn x86_relaxed_target() -> Target {
    let features = A64Features::new(false, false);
    Target::new(features, features).unwrap()
}

/// `LSR W16, W16, #13`：32 位回绕守卫的特征字。
const LSR_W16_13: u32 = 0x530d_7e10;

#[test]
fn x86_zero_disp_shadow_uses_uxtw_without_wrap_guard() {
    // mov eax, [esi]; add eax, [esi]; mov [esi], eax（3 次零位移访问，无有位移访问）
    let code: [u8; 6] = [0x8b, 0x06, 0x03, 0x06, 0x89, 0x06];
    let words = compile_words(Isa::X86, 0x1000, &code, x86_lrcpc2_target());
    let add_x29_uxtw_w6 = Shadows::load_word(Isa::X86, 6, 29);
    assert!(
        words.contains(&add_x29_uxtw_w6),
        "missing UXTW shadow load for ESI: {words:08x?}"
    );
    assert!(
        !words.contains(&LSR_W16_13),
        "zero-disp shadow must not emit 32-bit wrap guard: {words:08x?}"
    );
    assert!(
        words.contains(&encode_ldapur(Width::Word, 1, 0, 0, 29)),
        "expected LDAPUR W0, [X29, #0]: {words:08x?}"
    );
    assert!(
        words.contains(&encode_stlur(Width::Word, 0, 0, 29)),
        "expected STLUR W0, [X29, #0]: {words:08x?}"
    );
}

#[test]
fn x86_displaced_shadow_guards_wrap_folds_simm9_and_hoists_loops() {
    let target = x86_lrcpc2_target();
    let add_x29_uxtw_w6 = Shadows::load_word(Isa::X86, 6, 29);

    // 1. 直线段 3 次 simm9 访存（score=4 >= 4）：带 3 指令回绕守卫与冷慢路径，热路径折叠为单条 LDAPUR/STLUR。
    // mov eax, [esi+4]; add eax, [esi+8]; mov [esi+12], eax
    let straight3: [u8; 9] = [0x8b, 0x46, 0x04, 0x03, 0x46, 0x08, 0x89, 0x46, 0x0c];
    let words = compile_words(Isa::X86, 0x1000, &straight3, target);
    assert!(
        words.contains(&LSR_W16_13),
        "missing wrap guard: {words:08x?}"
    );
    assert!(
        words.contains(&add_x29_uxtw_w6),
        "missing UXTW shadow load: {words:08x?}"
    );
    assert!(
        words.contains(&encode_ldapur(Width::Word, 1, 4, 0, 29)),
        "expected LDAPUR W0, [X29, #4]: {words:08x?}"
    );
    assert!(
        words.contains(&encode_stlur(Width::Word, 12, 0, 29)),
        "expected STLUR W0, [X29, #12]: {words:08x?}"
    );

    // 2. 直线段仅 2 次 simm9 访存（score=2 < 4）：不建受守卫影子，避免无净收益的慢路径体。
    // mov eax, [esi+4]; mov edx, [esi+8]
    let straight2: [u8; 6] = [0x8b, 0x46, 0x04, 0x8b, 0x56, 0x08];
    let words2 = compile_words(Isa::X86, 0x1000, &straight2, target);
    assert!(
        !words2.contains(&LSR_W16_13),
        "2-use straight block must not emit guarded shadow: {words2:08x?}"
    );

    // 3. 自然循环单次 simm9 访存（score=16 >= 4）：守卫与 UXTW 影子提到循环头前，循环体内零重装。
    // 0x1000: nop; 0x1001: add eax, [esi+8]; sub ecx, 1; jne 0x1001; xor eax, eax
    let lp: [u8; 11] = [
        0x90, 0x03, 0x46, 0x08, 0x83, 0xe9, 0x01, 0x75, 0xf8, 0x31, 0xc0,
    ];
    let lp_words = compile_words(Isa::X86, 0x1000, &lp, target);
    let (branch_idx, head_idx) = backward_branch_span(&lp_words);
    assert!(
        lp_words[..head_idx].contains(&add_x29_uxtw_w6),
        "loop shadow must hoist before loop head: {lp_words:08x?}"
    );
    assert!(
        !lp_words[head_idx..=branch_idx].contains(&add_x29_uxtw_w6)
            && !lp_words[head_idx..=branch_idx].contains(&LSR_W16_13),
        "loop body must not reload or re-guard shadow: {lp_words:08x?}"
    );
    assert!(
        lp_words[head_idx..=branch_idx]
            .iter()
            .any(|&w| (w & 0x3f20_0c00) == 0x1900_0000 && ((w >> 5) & 31) == 29),
        "loop body must fold into LDAPUR [X29, #8]: {lp_words:08x?}"
    );
}

#[test]
fn x86_direct_32bit_lea_and_plain_disp_eliminate_redundant_truncation() {
    let target = x86_relaxed_target();

    // lea eax, [esp + 0x10] (8d 44 24 10) -> 单条 ADD W0, W4, #0x10 (0x1100_4080)，无 MOV W0, W16。
    let lea_disp = compile_words(Isa::X86, 0x1000, &[0x8d, 0x44, 0x24, 0x10], target);
    assert!(lea_disp.contains(&0x1100_4080), "{lea_disp:08x?}");
    assert!(
        !lea_disp.contains(&0x2a10_03e0),
        "redundant mov w0, w16: {lea_disp:08x?}"
    );

    // lea eax, [esi + ecx*4 + 8] (8d 44 8e 08) -> ADD W16, W6, W1, LSL #2 + ADD W0, W16, #8。
    let lea_sib = compile_words(Isa::X86, 0x1000, &[0x8d, 0x44, 0x8e, 0x08], target);
    assert!(lea_sib.contains(&0x0b01_08d0), "{lea_sib:08x?}");
    assert!(lea_sib.contains(&0x1100_2200), "{lea_sib:08x?}");
    assert!(!lea_sib.contains(&0x2a10_03e0), "{lea_sib:08x?}");

    // Relaxed 模式下单次 mov eax, [esi+0x10] -> ADD W16, W6, #0x10 + LDR W0, [X27, X16]（2 指令）。
    let plain_load = compile_words(Isa::X86, 0x1000, &[0x8b, 0x46, 0x10], target);
    assert!(plain_load.contains(&0x1100_40d0), "{plain_load:08x?}");
    assert!(plain_load.contains(&0xb870_6b60), "{plain_load:08x?}");
}

#[test]
fn x86_x87_cached_run_hoists_guarded_shadows_and_folds_ldapur_stlur() {
    let target = x86_lrcpc2_target();
    // fld dword [esi+4]; fmul dword [esi+8]; fadd dword [esi+12]; fstp dword [esi+16]
    let butterfly: [u8; 12] = [
        0xd9, 0x46, 0x04, 0xd8, 0x4e, 0x08, 0xd8, 0x46, 0x0c, 0xd9, 0x5e, 0x10,
    ];
    let words = compile_words(Isa::X86, 0x1000, &butterfly, target);
    assert!(words.contains(&Shadows::load_word(Isa::X86, 6, 29)));
    assert!(
        words.contains(&encode_ldapur(Width::Word, 1, 4, 23, 29)),
        "expected folded FLD LDAPUR [X29, #4]: {words:08x?}"
    );
    assert!(
        words.contains(&encode_ldapur(Width::Word, 1, 8, 23, 29)),
        "expected folded FMUL LDAPUR [X29, #8]: {words:08x?}"
    );
    assert!(
        words.contains(&encode_stlur(Width::Word, 16, 23, 29)),
        "expected folded FSTP STLUR [X29, #16]: {words:08x?}"
    );
}
