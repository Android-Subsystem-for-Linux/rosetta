//! 前缀逐词与完整 live bank 恢复；不把纯模拟恢复当真机信号验收。
use super::*;
use crate::state::NativeControl;

#[test]
fn source_stub_and_target_prefix_only_touch_scratch_and_keep_pending_sticky() {
    let code = artifact(0x1000, &[0x8b01_0000]);
    let prefix = code.chain_offset().unwrap();
    assert_eq!(code.code().len() as u32, prefix + 32);
    let source = prefix - 28;
    let expected = [
        ldr(16, 28, Frame::CONTROL),
        0xb400_0090,
        ldr(17, 16, NativeControl::DISPATCH as u32),
        0xb400_0051,
        0xd61f_0220,
    ];
    for (index, expected) in expected.into_iter().enumerate() {
        assert_eq!(word(&code, source + index as u32 * 4), expected);
    }
    let expected = [
        0xd503_24df,
        ldr(16, 16, NativeControl::PENDING as u32), // x16 = dispatcher Control.
        0xb940_0210,                                // Same-thread pending word.
        0x3500_0050,
    ];
    for (index, expected) in expected.into_iter().enumerate() {
        assert_eq!(word(&code, prefix + index as u32 * 4), expected);
    }
    assert_eq!(branch_target(&code, prefix + 16), 0);
    assert_eq!(word(&code, prefix + 20), 0xd280_0031); // Jump/len0, movz x17,#1
    assert_eq!(
        word(&code, prefix + 24),
        0xf900_0000 | ((Frame::EXIT / 8) << 10) | (28 << 5) | 17
    );
    assert_eq!(branch_target(&code, prefix + 28), prefix - 8);
    // 原 stop 之前的 source stub 也必须完整可恢复，不允许 metadata 空洞。
    for offset in (source..prefix).step_by(4) {
        assert!(code.state_points().iter().any(|point| point.start <= offset
            && offset < point.end
            && point.pc == Pc::Exit
            && point.layout == 0
            && !point.memory));
    }
}

#[test]
fn every_prefix_word_recovers_the_destination_live_bank_with_raw_layout_zero() {
    let code = artifact(0x1000, &[0x8b01_0000]);
    let prefix = code.chain_offset().unwrap();
    let mut saved = Frame::new(Isa::A64);
    saved.gpr = core::array::from_fn(|index| 0x1000_0000_0000_0000 | index as u64);
    saved.tls = [1, 2, 3, 4];
    saved.pc = 0x1000;
    saved.sp = 0x8800;
    saved.window_base = 0x7f00_0000_0000;
    saved.exit = ExitKind::Call.encode(4); // 源边残留的 Call 不属于目标前缀。
    saved.flags = 0x8000_0000_0000_0201;
    for nzcv in 0..16 {
        let mut state = native(&saved, nzcv << 28);
        // A64 generated code runs with the hardware SP at window base + guest SP.
        state.sp = saved.window_base + saved.sp;
        state.gpr = core::array::from_fn(|index| 0x2000_0000_0000_0000 | index as u64);
        state.q = core::array::from_fn(|index| [index as u8 + 1; 16]);
        state.fpcr = 0x400000;
        state.fpsr = 0x8000000;
        let expected_gpr = core::array::from_fn(|index| {
            if matches!(index, 16 | 17 | 18 | 27 | 28) {
                saved.gpr[index]
            } else {
                state.gpr[index]
            }
        });
        for offset in (prefix..code.code().len() as u32).step_by(4) {
            let point = code
                .state_points()
                .iter()
                .find(|point| point.start <= offset && offset < point.end)
                .unwrap();
            assert_eq!(
                (point.pc, point.layout, point.memory),
                (Pc::Guest(0x1000), 0, false)
            );
            let recovered = code.recover(offset, &state, &saved, false).unwrap();
            assert_eq!(recovered.pc, 0x1000);
            assert_eq!(recovered.gpr, expected_gpr);
            assert_eq!(recovered.q, state.q);
            assert_eq!(recovered.tls, saved.tls);
            assert_eq!(recovered.sp, saved.sp);
            assert_eq!(recovered.fpcr, state.fpcr);
            assert_eq!(recovered.fpsr, state.fpsr);
            assert_eq!(recovered.flags, saved.flags | (nzcv << 28));
        }
    }
}
