//! 出口查表逐词与完整 live bank 恢复；不把纯模拟恢复当真机信号验收。
use super::*;

fn lookup(code: &Artifact) -> std::ops::Range<u32> {
    let start = (0..code.code().len() as u32)
        .step_by(4)
        .find(|&offset| lookup_start(code, offset))
        .unwrap();
    // 常数目标是单条原地 B 指令，未准入时指向产物末尾的离场桩。
    if code
        .exit_slots()
        .iter()
        .any(|slot| slot.offset == start && slot.branch_vacant().is_some())
    {
        return start..start + 4;
    }
    // 动态目标的缓存命中与查表命中各有一条 BR x17；未命中路径从写 Frame.exit 开始。
    let exit = 0xf900_0000 | ((Frame::EXIT / 8) << 10) | (28 << 5) | 17;
    let stop = (start..code.code().len() as u32)
        .step_by(4)
        .find(|&offset| word(code, offset) == exit)
        .unwrap();
    let end = (start..stop)
        .step_by(4)
        .rfind(|&offset| word(code, offset) == 0xd61f_0220)
        .unwrap();
    start..end + 4
}

#[test]
fn direct_exits_emit_inline_branches_sharing_one_vacant_stub_without_data_slots() {
    let pc = 0x12_3456_7000;
    // CBZ x0, pc; B pc：两个出口同一目标；CBZ 走 far_exit，B 原地发射，共用同一离场桩。
    let code = artifact(pc - 0x40, &[0xb400_0200, 0x1400_000f]);
    let [inline_slot, far_slot] = code.exit_slots() else {
        panic!("expected two branch slots: {:?}", code.exit_slots());
    };
    let (ExitSlotKind::Branch { vacant }, ExitSlotKind::Branch { vacant: far_vacant }) =
        (inline_slot.kind, far_slot.kind)
    else {
        panic!("expected Branch slots: {:?}", code.exit_slots());
    };
    assert_eq!(
        vacant, far_vacant,
        "same (isa, pc, kind, len) shares one vacant stub"
    );
    assert_eq!((inline_slot.pc, inline_slot.isa), (pc, Isa::A64));
    assert_eq!((far_slot.pc, far_slot.isa), (pc, Isa::A64));
    // 偏移 0 为 CBZ x0, =>far_exit，偏移 4 为内联 B =>vacant，far_exit 在其后，离场桩再在其后。
    assert_eq!(inline_slot.offset, 4);
    assert!(far_slot.offset > inline_slot.offset);
    assert!(vacant > far_slot.offset);
    assert_eq!(branch_target(&code, inline_slot.offset), vacant);
    assert_eq!(branch_target(&code, far_slot.offset), vacant);
    // 无 8 字节尾部数据槽：全部字节均为代码并被 StatePoint 覆盖。
    assert_eq!(
        code.state_points().last().unwrap().end,
        code.code().len() as u32
    );
}

#[test]
fn every_lookup_word_recovers_the_committed_target_and_live_bank() {
    // B 的常数目标与 RET 的 X30 目标都在查表期间才写入 Frame.pc（未命中时）。
    for (instruction, pc) in [
        (0x1400_0004, Pc::TargetConstant(0x1010)),
        (0xd65f_03c0, Pc::TargetRegister(30)),
    ] {
        let code = artifact(0x1000, &[instruction]);
        let mut saved = Frame::new(Isa::A64);
        saved.gpr = core::array::from_fn(|index| 0x1000_0000_0000_0000 | index as u64);
        saved.tls = [1, 2, 3, 4];
        saved.pc = 0x7700; // 与目标无关的旧值。
        saved.sp = 0x8800;
        saved.window_base = 0x7f00_0000_0000;
        saved.exit = ExitKind::Syscall.encode(4); // 查表路径不写出口类型。
        saved.flags = 0x8000_0000_0000_0201;
        for nzcv in [0, 0x9] {
            let mut state = native(&saved, nzcv << 28);
            state.sp = saved.window_base + saved.sp;
            state.gpr = core::array::from_fn(|index| 0x2000_0000_0000_0000 | index as u64);
            state.q = core::array::from_fn(|index| [index as u8 + 1; 16]);
            let expected_gpr = core::array::from_fn(|index| {
                if matches!(index, 16 | 17 | 18 | 27 | 28) {
                    saved.gpr[index]
                } else {
                    state.gpr[index]
                }
            });
            // 常数目标还要覆盖离场桩：转移已提交，直到跳往离场出口的 B。
            let stub = code
                .exit_slots()
                .first()
                .and_then(crate::backend::ExitSlot::branch_vacant)
                .map_or(0..0, |vacant| {
                    let end = (vacant..code.code().len() as u32)
                        .step_by(4)
                        .find(|&offset| word(&code, offset) >> 26 == 0b000101)
                        .unwrap();
                    vacant..end + 4
                });
            for offset in lookup(&code).step_by(4).chain(stub.step_by(4)) {
                let point = code
                    .state_points()
                    .iter()
                    .find(|point| point.start <= offset && offset < point.end)
                    .unwrap();
                assert_eq!(
                    (point.pc, point.layout, point.memory),
                    (pc, 0, false),
                    "{instruction:08x} +{offset}"
                );
                let recovered = code.recover(offset, &state, &saved, false).unwrap();
                let target = match pc {
                    Pc::TargetConstant(target) => target,
                    _ => state.gpr[30],
                };
                assert_eq!(recovered.pc, target);
                assert_eq!(recovered.exit, saved.exit);
                assert_eq!(recovered.gpr, expected_gpr);
                assert_eq!(recovered.q, state.q);
                assert_eq!(recovered.sp, saved.sp);
                assert_eq!(recovered.flags, saved.flags | (nzcv << 28));
            }
        }
    }
}

#[test]
fn table_exit_invalidates_lookup_pc_before_writing_entry() {
    const STR_PC: u32 = 0xf900_0230; // str x16, [x17]
    const STR_ENTRY: u32 = 0xf900_0630; // str x16, [x17, #8]
    const DMB_ISH: u32 = 0xd503_3bbf;

    let a64 = artifact(0x1000, &[0xd65f_03c0]); // ret
    let x64 = Compiler::compile(
        Source::new(Isa::X64, 0x1000, &[0xff, 0xe3][..]).unwrap(),
        target(),
    )
    .unwrap();
    for (name, code) in [("a64 ret", a64), ("x64 jmp rbx", x64)] {
        let words: Vec<_> = (0..code.code().len() as u32)
            .step_by(4)
            .map(|offset| word(&code, offset))
            .collect();
        let dmb = words
            .iter()
            .position(|&instruction| instruction == DMB_ISH)
            .unwrap_or_else(|| panic!("{name}: missing dmb ish in table_exit"));
        let stores: Vec<_> = words[..dmb]
            .iter()
            .copied()
            .filter(|&instruction| instruction == STR_PC || instruction == STR_ENTRY)
            .collect();
        assert_eq!(
            stores,
            [STR_PC, STR_ENTRY, STR_PC],
            "{name}: lookup writeback must invalidate pc before overwriting entry"
        );
    }
}
