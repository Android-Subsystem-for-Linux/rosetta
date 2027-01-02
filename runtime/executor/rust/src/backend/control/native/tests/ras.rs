//! x86/x64 硬件 RSB 返回地址栈（RAS）的代码生成、逐字恢复与基址影子校验。
use super::*;

const BLR_X17: u32 = 0xd63f_0220;
const RET_X30: u32 = 0xd65f_03c0;

fn compile_x86_family(isa: Isa, pc: u64, bytes: &[u8]) -> Artifact {
    Compiler::compile(Source::new(isa, pc, bytes).unwrap(), target()).unwrap()
}

fn call_target(code: &Artifact, offset: u32) -> u32 {
    let instruction = word(code, offset);
    assert_eq!(instruction & 0xfc00_0000, 0x9400_0000, "{instruction:08x}");
    (i64::from(offset) + i64::from((instruction << 6) as i32 >> 6) * 4)
        .try_into()
        .unwrap()
}

#[test]
fn x86_and_x64_direct_and_indirect_calls_emit_ras_bl_blr_and_tracked_ret_pad() {
    for isa in [Isa::X86, Isa::X64] {
        let pc = 0x10_0000u64;
        // 直接 CALL +0x1000（length = 5，next_pc = pc + 5）。
        let direct = compile_x86_family(isa, pc, &[0xe8, 0x00, 0x10, 0x00, 0x00]);
        let call_slot = direct
            .exit_slots()
            .iter()
            .find(|s| s.pc == pc + 5 + 0x1000)
            .expect("direct call target slot");
        let ExitSlotKind::Call { vacant } = call_slot.kind else {
            panic!("{isa:?}: direct CALL must emit Call slot: {call_slot:?}");
        };
        assert_eq!(call_target(&direct, call_slot.offset), vacant);
        let pad_slot = direct
            .exit_slots()
            .iter()
            .find(|s| s.pc == pc + 5)
            .expect("direct CALL must emit tracked ret_pad Branch slot");
        let ExitSlotKind::Branch { vacant: pad_vacant } = pad_slot.kind else {
            panic!("{isa:?}: ret_pad must be a tracked Branch slot: {pad_slot:?}");
        };
        assert_eq!(pad_slot.offset, call_slot.offset + 4);
        assert_eq!(branch_target(&direct, pad_slot.offset), pad_vacant);

        // 校验直接 CALL 从压栈后至 BL 的每个字恢复到 TargetConstant(target)，返回垫恢复到 TargetConstant(next_pc)。
        let call_point = direct
            .state_points()
            .iter()
            .find(|p| p.start <= call_slot.offset && call_slot.offset < p.end)
            .unwrap();
        assert_eq!(
            (call_point.pc, call_point.layout, call_point.memory),
            (Pc::TargetConstant(pc + 5 + 0x1000), 0, false)
        );
        let pad_point = direct
            .state_points()
            .iter()
            .find(|p| p.start <= pad_slot.offset && pad_slot.offset < p.end)
            .unwrap();
        assert_eq!(
            (pad_point.pc, pad_point.layout, pad_point.memory),
            (Pc::TargetConstant(pc + 5), 0, false)
        );

        // `call $+5`（E8 00 00 00 00）：PIC 惯用法不压 RAS，发射普通 Branch 槽且不含 BL。
        let pic = compile_x86_family(isa, pc, &[0xe8, 0x00, 0x00, 0x00, 0x00]);
        assert!(
            pic.exit_slots()
                .iter()
                .all(|s| matches!(s.kind, ExitSlotKind::Branch { .. })),
            "{isa:?}: call $+5 must skip RAS and emit Branch only: {:?}",
            pic.exit_slots()
        );
        assert!(
            !(0..pic.code().len() as u32)
                .step_by(4)
                .any(|off| word(&pic, off) & 0xfc00_0000 == 0x9400_0000),
            "{isa:?}: call $+5 must not emit BL"
        );

        // 间接 CALL eax / rax（FF D0，length = 2，next_pc = pc + 2）。
        let indirect = compile_x86_family(isa, pc, &[0xff, 0xd0]);
        let words: Vec<u32> = (0..indirect.code().len() as u32)
            .step_by(4)
            .map(|off| word(&indirect, off))
            .collect();
        let blr_idx = words
            .iter()
            .position(|&w| w == BLR_X17)
            .expect("indirect CALL must emit BLR x17");
        let blr_off = (blr_idx * 4) as u32;
        let pad_slot = indirect
            .exit_slots()
            .iter()
            .find(|s| s.pc == pc + 2)
            .expect("indirect CALL must emit tracked ret_pad Branch slot");
        assert!(matches!(pad_slot.kind, ExitSlotKind::Branch { .. }));
        assert_eq!(pad_slot.offset, blr_off + 4);
        // 冷查表命中必须跳回内联 `blr x17`，保证首次冷命中同样压入 CPU 硬件 RSB。
        assert!(
            (blr_off + 4..indirect.code().len() as u32)
                .step_by(4)
                .any(|off| word(&indirect, off) & 0xfc00_0000 == 0x1400_0000
                    && branch_target(&indirect, off) == blr_off),
            "{isa:?}: cold table_exit hit must branch back to inline BLR x17"
        );
    }
}

#[test]
fn x86_and_x64_ret_ras_recovery_and_dedicated_x30_shadow_verification() {
    for isa in [Isa::X86, Isa::X64] {
        let pc = 0x10_0000u64;
        // 含两个高收益基址（占满 x29 与 x30 两个专用基址影子）并以 RET 结尾，验证 RET x30 不触发影子校验失败。
        // add eax, [esi]; add eax, [edi]; add eax, [esi]; add eax, [edi]; add eax, [esi]; add eax, [edi]; ret
        let bytes: &[u8] = if isa == Isa::X86 {
            &[
                0x03, 0x06, 0x03, 0x07, 0x03, 0x06, 0x03, 0x07, 0x03, 0x06, 0x03, 0x07, 0xc3,
            ]
        } else {
            &[
                0x48, 0x03, 0x06, 0x48, 0x03, 0x07, 0x48, 0x03, 0x06, 0x48, 0x03, 0x07, 0x48, 0x03,
                0x06, 0x48, 0x03, 0x07, 0xc3,
            ]
        };
        let code = compile_x86_family(isa, pc, bytes);
        let words: Vec<u32> = (0..code.code().len() as u32)
            .step_by(4)
            .map(|off| word(&code, off))
            .collect();
        let ret_idx = words
            .iter()
            .position(|&w| w == RET_X30)
            .expect("x86/x64 RET must emit ARM64 RET fast path");
        let ret_off = (ret_idx * 4) as u32;
        let ret_guest_pc = pc + bytes.len() as u64 - 1;

        // 确认 x30 专用影子在块内成功保留（存在 `add x30, x27, ...`）。
        assert!(
            words
                .iter()
                .any(|&w| (w & 0xff00_03ff) == 0x8b00_037e || (w & 0xffe0_ffff) == 0x8b20_437e),
            "{isa:?}: dedicated x30 shadow must survive verify() when block ends in RET"
        );

        // `RET`（0xd65f_03c0）本身处在已提交恢复点 `TargetRegister(23)`；其下一字 `=>lookup_cache:`
        // 必须恢复回提交前的 `Guest(ret_guest_pc)`！
        let at_ret = code
            .state_points()
            .iter()
            .find(|p| p.start <= ret_off && ret_off < p.end)
            .unwrap();
        assert_eq!(
            (at_ret.pc, at_ret.layout, at_ret.memory),
            (Pc::TargetRegister(23), 0, false),
            "{isa:?}: RET instruction must sit at committed TargetRegister(23)"
        );
        let at_fallback = code
            .state_points()
            .iter()
            .find(|p| p.start <= ret_off + 4 && ret_off + 4 < p.end)
            .unwrap();
        assert_eq!(
            (at_fallback.pc, at_fallback.layout, at_fallback.memory),
            (Pc::Guest(ret_guest_pc), 0, false),
            "{isa:?}: mismatch fallback after RET must restore pre-commit Guest(ret_pc)"
        );
    }
}
