//! 来源折叠的 guest 数据：常数内存目标成为常数出口，已登记的 INT3 带着条目进入 bridge。
use super::*;
use crate::source::{Bridge, Reads};
use std::sync::Arc;

const PC: u64 = 0x1000;
/// `[RIP+0x1ffa]` 从 PC 处 6 字节指令算起的目标槽。
const SLOT: u64 = 0x3000;
const JUMP: [u8; 6] = [0xff, 0x25, 0xfa, 0x1f, 0, 0];
const CALL: [u8; 6] = [0xff, 0x15, 0xfa, 0x1f, 0, 0];

fn compile(bytes: &[u8], reads: Reads) -> Artifact {
    Compiler::compile(
        Source::new(Isa::X64, PC, bytes).unwrap().with_reads(reads),
        target(),
    )
    .unwrap()
}

fn slot(value: u64) -> Reads {
    Reads::new(
        vec![(SLOT, Arc::from(value.to_le_bytes().as_slice()))],
        None,
    )
    .unwrap()
}

fn code_words(code: &Artifact) -> Vec<u32> {
    (0..code.code().len() as u32)
        .step_by(4)
        .map(|offset| word(code, offset))
        .collect()
}

/// LDR（literal）读到的 64 位常数。
fn literal(code: &Artifact, offset: u32) -> u64 {
    let instruction = word(code, offset);
    assert_eq!(instruction & 0xff00_0000, 0x5800_0000, "{instruction:08x}");
    let at = (i64::from(offset) + i64::from((instruction << 8) as i32 >> 13) * 4) as usize;
    u64::from_le_bytes(code.code()[at..at + 8].try_into().unwrap())
}

#[test]
fn folded_memory_targets_are_constant_exits_without_a_load() {
    for (bytes, stores) in [(JUMP, 0), (CALL, 1)] {
        let dynamic = compile(&bytes, Reads::default());
        let accesses = |code: &Artifact| code.state_points().iter().filter(|p| p.memory).count();
        let slots = |code: &Artifact| code.exit_slots().iter().map(|s| s.pc).collect::<Vec<_>>();
        assert_eq!(accesses(&dynamic), 1 + stores);
        assert!(!slots(&dynamic).contains(&0x2_0000));

        let folded = compile(&bytes, slot(0x2_0000));
        // 只剩 CALL 压栈的 store；常数出口在原地发射单条 B（JMP）或 BL（CALL）=>vacant。
        assert_eq!(accesses(&folded), stores);
        assert!(slots(&folded).contains(&0x2_0000));
        let exit = folded
            .exit_slots()
            .iter()
            .find(|slot| slot.pc == 0x2_0000)
            .expect("folded target must have an exit slot");
        if stores == 0 {
            let ExitSlotKind::Branch { vacant } = exit.kind else {
                panic!("folded constant jump must use Branch slot: {exit:?}");
            };
            assert_eq!(branch_target(&folded, exit.offset), vacant);
        } else {
            let ExitSlotKind::Call { vacant } = exit.kind else {
                panic!("folded constant call must use Call slot: {exit:?}");
            };
            let call_word = word(&folded, exit.offset);
            assert_eq!(call_word & 0xfc00_0000, 0x9400_0000);
            let target_off: u32 = (i64::from(exit.offset)
                + i64::from((call_word << 6) as i32 >> 6) * 4)
                .try_into()
                .unwrap();
            assert_eq!(target_off, vacant);
            // 返回垫必须紧跟 BL，且作为受跟踪 Branch 槽指向 PC + 6。
            let ret_pad = folded
                .exit_slots()
                .iter()
                .find(|slot| slot.pc == PC + 6)
                .expect("RAS call must emit tracked ret_pad Branch slot");
            assert_eq!(ret_pad.offset, exit.offset + 4);
            assert!(matches!(ret_pad.kind, ExitSlotKind::Branch { .. }));
        }
        let words = code_words(&folded);
        assert!(
            !words.iter().any(|&w| w & 0xff00_001f == 0x5800_0011),
            "constant exit must not emit LDR x17, literal: {words:08x?}"
        );
        assert!(!folded.rebase_safe);

        // 读取没有覆盖目标槽时照常访存。
        let elsewhere = compile(
            &bytes,
            Reads::new(vec![(SLOT + 8, Arc::from([0u8; 8].as_slice()))], None).unwrap(),
        );
        assert_eq!(accesses(&elsewhere), 1 + stores);
    }
}

#[test]
fn noncanonical_folded_targets_fault_before_any_stack_effect() {
    for bytes in [JUMP, CALL] {
        let folded = compile(&bytes, slot(1 << 47));
        assert!(!folded.exit_slots().iter().any(|slot| slot.pc == 1 << 47));
        assert!(!folded.state_points().iter().any(|point| point.memory));
        let kind = ExitKind::X64GeneralProtection.encode(6);
        let words = code_words(&folded);
        assert!(
            words.windows(2).any(|pair| {
                pair[1] == 0xf900_0000 | ((Frame::EXIT / 8) << 10) | (28 << 5) | 17
                    && pair[0] == 0xd280_0011 | ((kind as u32) << 5)
            }),
            "{words:08x?}"
        );
    }
}

#[test]
fn registered_int3_enters_the_bridge_past_the_probe() {
    let bridge = Bridge {
        pc: PC,
        target: 0x12_3456_7890,
        continuation: PC + 0x13,
    };
    let empty = || Arc::from([0u8; 24].as_slice());
    let folded = compile(
        &[0xcc],
        Reads::new(vec![(SLOT, empty())], Some(bridge)).unwrap(),
    );
    let words = code_words(&folded);
    let first = words
        .iter()
        .position(|&w| w & 0xff00_001f == 0x5800_0017)
        .unwrap() as u32;
    // LDR X23/X25/X26 (literal) 是 INT3 地址、A64 目标与 x64 续点。
    for (index, (register, value)) in [(23, PC), (25, bridge.target), (26, bridge.continuation)]
        .into_iter()
        .enumerate()
    {
        let offset = (first + index as u32) * 4;
        assert_eq!(word(&folded, offset) & 0x1f, register);
        assert_eq!(literal(&folded, offset), value);
    }
    let first = first as usize;
    // 对齐的 A64 目标紧接一条 `ldr x24, =>slot` 读取跨 ISA 常数数据出口槽（ExitSlotKind::Data）。
    assert_eq!(words[first + 3] & 0xff00_001f, 0x5800_0018, "{words:08x?}");
    assert_eq!(literal(&folded, (first as u32 + 3) * 4), 0);
    assert!(
        folded
            .exit_slots()
            .iter()
            .any(|s| s.isa == Isa::A64 && s.pc == bridge.target && s.kind == ExitSlotKind::Data),
        "{:?}",
        folded.exit_slots()
    );
    assert_eq!(
        words[first + 4..first + 7],
        [
            ldr(17, 28, Frame::INTERWORK),
            0x9100_0000 | (Frame::INTERWORK_BRIDGE_DIRECT << 10) | (17 << 5) | 17,
            0xd61f_0220,
        ]
    );
    assert!(!folded.rebase_safe);

    // 未对齐或越出 GUEST_BITS（39 位）的 A64 目标不建跨 ISA 槽，改发 `mov x24, xzr` 走查表/SIGBUS。
    for bad_target in [bridge.target + 1, 0x7f12_3456_7890] {
        let bad = compile(
            &[0xcc],
            Reads::new(
                vec![(SLOT, empty())],
                Some(Bridge {
                    target: bad_target,
                    ..bridge
                }),
            )
            .unwrap(),
        );
        assert!(
            !bad.exit_slots().iter().any(|s| s.isa == Isa::A64),
            "{bad_target:#x}: {:?}",
            bad.exit_slots()
        );
        let bad_words = code_words(&bad);
        let start = bad_words
            .iter()
            .position(|&w| w & 0xff00_001f == 0x5800_0017)
            .unwrap();
        assert_eq!(bad_words[start + 3], 0xaa1f_03f8, "mov x24, xzr");
    }

    // 缓存里没有这一项（或条目属于另一个地址）时仍从调用段起点查缓存。
    for bridge in [
        None,
        Some(Bridge {
            pc: PC + 1,
            ..bridge
        }),
    ] {
        let dynamic = compile(&[0xcc], Reads::new(vec![(SLOT, empty())], bridge).unwrap());
        let words = code_words(&dynamic);
        // 常数落空出口改为原地 B，整份产物不含任何 LDR（literal）。
        assert!(!words.iter().any(|&w| w & 0xff00_0000 == 0x5800_0000));
        let door = words
            .iter()
            .position(|&w| w == ldr(17, 28, Frame::INTERWORK))
            .unwrap();
        assert_eq!(words[door + 1], 0xd61f_0220);
    }
}

#[test]
fn a64_folded_plt_emits_constant_exit_slot_and_preserves_step_recovery() {
    // 0x1000: ADRP X16, #0x3000; LDR X17, [X16, #0x10]; ADD X16, X16, #0x10; BR X17
    let plt_words: [u32; 4] = [0xd000_0010, 0xf940_0a11, 0x9100_4210, 0xd61f_0220];
    let plt_bytes: Vec<u8> = plt_words.into_iter().flat_map(u32::to_le_bytes).collect();
    let got_addr = 0x3010u64;
    let target_pc = 0x2_0000u64;

    let dynamic = Compiler::compile(
        Source::new(Isa::A64, PC, plt_bytes.as_slice()).unwrap(),
        target(),
    )
    .unwrap();
    assert_eq!(
        dynamic.state_points().iter().filter(|p| p.memory).count(),
        1
    );
    assert!(!dynamic.exit_slots().iter().any(|s| s.pc == target_pc));

    let reads = Reads::new(
        vec![(got_addr, Arc::from(target_pc.to_le_bytes().as_slice()))],
        None,
    )
    .unwrap();
    let folded = Compiler::compile(
        Source::new(Isa::A64, PC, plt_bytes.as_slice())
            .unwrap()
            .with_reads(reads),
        target(),
    )
    .unwrap();
    assert_eq!(folded.state_points().iter().filter(|p| p.memory).count(), 0);
    let plt_exit = folded
        .exit_slots()
        .iter()
        .find(|s| s.pc == target_pc)
        .expect("folded PLT must emit Branch exit slot");
    let ExitSlotKind::Branch { vacant } = plt_exit.kind else {
        panic!("folded PLT exit must be Branch: {plt_exit:?}");
    };
    assert_eq!(plt_exit.offset, 16);
    assert_eq!(branch_target(&folded, 16), vacant);
    assert!(!folded.rebase_safe);

    // 核对 5 条热路径指令每个偏移点的精确恢复（adrp -> load -> add -> branch）。
    let mut saved = Frame::new(Isa::A64);
    saved.gpr[16] = 0xaaaa;
    saved.gpr[17] = 0xbbbb;
    let native = crate::recovery::NativeState {
        gpr: saved.gpr,
        sp: 0,
        pc: 0,
        flags: 0,
        q: saved.q,
        fpcr: 0,
        fpsr: 0,
        syndrome: None,
    };
    let at_entry = folded.recover(0, &native, &saved, false).unwrap();
    assert_eq!(
        (at_entry.pc, at_entry.gpr[16], at_entry.gpr[17]),
        (PC, 0xaaaa, 0xbbbb)
    );
    let at_load = folded.recover(4, &native, &saved, false).unwrap();
    assert_eq!(
        (at_load.pc, at_load.gpr[16], at_load.gpr[17]),
        (PC + 4, 0x3000, 0xbbbb)
    );
    saved.gpr[17] = target_pc;
    let at_add = folded.recover(8, &native, &saved, false).unwrap();
    assert_eq!(
        (at_add.pc, at_add.gpr[16], at_add.gpr[17]),
        (PC + 8, 0x3000, target_pc)
    );
    saved.gpr[16] = got_addr;
    let at_exit = folded.recover(16, &native, &saved, false).unwrap();
    assert_eq!(
        (at_exit.pc, at_exit.gpr[16], at_exit.gpr[17]),
        (target_pc, got_addr, target_pc)
    );
}
