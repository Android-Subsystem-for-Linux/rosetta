//! 纯产物验证：资格、出口查表与冷出口路由和 Call 的精确 LR 提交。
mod fold;
mod lookup;
mod ras;

use crate::{
    backend::{Artifact, Compiler, artifact::ExitSlotKind},
    frontend::{Block, Scan},
    ir::ExitKind,
    recovery::{NativeState, Pc},
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target},
};

fn target() -> Target {
    let features = A64Features::new(false, false);
    Target::new(features, features)
        .unwrap()
        .with_x64_address_width(crate::target::X64AddressWidth::Bits48)
}

fn artifact(start: u64, words: &[u32]) -> Artifact {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    Compiler::compile(Source::new(Isa::A64, start, bytes).unwrap(), target()).unwrap()
}

fn word(code: &Artifact, offset: u32) -> u32 {
    u32::from_le_bytes(
        code.code()[offset as usize..offset as usize + 4]
            .try_into()
            .unwrap(),
    )
}

fn branch_target(code: &Artifact, offset: u32) -> u32 {
    let instruction = word(code, offset);
    assert_eq!(instruction & 0xfc00_0000, 0x1400_0000);
    (i64::from(offset) + i64::from((instruction << 6) as i32 >> 6) * 4)
        .try_into()
        .unwrap()
}

fn ldr(register: u32, base: u32, offset: u32) -> u32 {
    0xf940_0000 | ((offset / 8) << 10) | (base << 5) | register
}

/// 出口查表的首字：常数目标为原地 `B` 分支槽，寄存器目标先取查找缓存项号，
/// Frame 目标先读 Frame.pc。
fn lookup_start(code: &Artifact, offset: u32) -> bool {
    let word = word(code, offset);
    code.exit_slots()
        .iter()
        .any(|slot| slot.offset == offset && slot.branch_vacant().is_some())
        || matches!(word & 0xffff_fc1f, 0xd342_3c10 | 0xd340_3410)
        || word == ldr(16, 28, Frame::PC)
}

fn native(saved: &Frame, flags: u64) -> NativeState {
    NativeState {
        gpr: saved.gpr,
        sp: 0x5555_0000,
        pc: 0,
        flags,
        q: saved.q,
        fpcr: saved.fpcr,
        fpsr: saved.fpsr,
        syndrome: None,
    }
}

#[test]
fn ordinary_isas_without_deferred_edges_chain_to_their_entry() {
    let ordinary = artifact(0x1000, &[0x8b01_0000]);
    assert_eq!(ordinary.chain_offset(), Some(0));
    let x64 = Compiler::compile(
        Source::new(Isa::X64, 0x1000, &[0x90][..]).unwrap(),
        target(),
    )
    .unwrap();
    assert_eq!(x64.chain_offset(), Some(0));
    // 不使用 reserved GPR 的 LLSC 仍属于 exclusive，不能看空别名表猜资格。
    assert_eq!(
        artifact(0x1000, &[0xc85f_7c20, 0xc802_7c20]).chain_offset(),
        None
    );
    let source = Source::new(Isa::A64, 0x1000, 0xc85f_7c20u32.to_le_bytes().to_vec()).unwrap();
    let partial = Block::partial(0x1000, source, target().guest_a64()).unwrap();
    assert!(!partial.deferred().is_empty());
    assert_eq!(
        Compiler::compile_block(partial, target())
            .unwrap()
            .chain_offset(),
        None
    );
}

#[test]
fn control_edges_look_up_the_table_but_syscall_and_full_ic_keep_the_real_stop() {
    for (instruction, chain) in [
        (0x1400_0004, true),
        (0x9400_0004, true),
        (0xd65f_03c0, true),
        (0xd400_0001, false),
    ] {
        let code = artifact(0x1000, &[instruction]);
        let words: Vec<_> = (0..code.code().len() as u32)
            .step_by(4)
            .map(|offset| word(&code, offset))
            .collect();
        // 指令本身的出口先于块尾的 Fallthrough：可衔接的边先查表，syscall 先写
        // 出口类型（movz x17,#Syscall|len4<<8）回 Rust。
        let table_at = (0..words.len()).find(|&index| lookup_start(&code, index as u32 * 4));
        let syscall = 0xd280_0011 | ((ExitKind::Syscall.encode(4) as u32) << 5);
        let syscall_at = words.iter().position(|&word| word == syscall);
        match (chain, table_at, syscall_at) {
            (true, Some(_), None) => {}
            (false, Some(table), Some(syscall)) => assert!(syscall < table),
            other => panic!("{instruction:08x}: {other:?}"),
        }
        let stop = words
            .windows(2)
            .position(|pair| pair == [ldr(17, 28, Frame::ENTRY), 0xd61f_0220])
            .unwrap() as u32
            * 4;
        // 每个出口（查表未命中或不可衔接）最终都跳到唯一的 stop。
        assert!(
            (0..stop)
                .step_by(4)
                .any(|offset| word(&code, offset) & 0xfc00_0000 == 0x1400_0000
                    && branch_target(&code, offset) == stop),
            "{instruction:08x}"
        );
    }
}

#[test]
fn blr_x30_captures_the_old_lr_before_partial_new_lr_materialization() {
    let start = 0x1234_5000;
    let code = artifact(start, &[0xd63f_03c0]);
    let store_pc_from_x30 = 0xf900_0000 | ((Frame::PC / 8) << 10) | (28 << 5) | 30;
    assert_eq!(word(&code, 0), store_pc_from_x30);
    // 带 LR 绑定的提交点：MOVZ/MOVK 未完成时按完整新 LR 恢复。
    let points: Vec<_> = code
        .state_points()
        .iter()
        .filter(|point| point.pc == Pc::Target && point.layout != 0)
        .collect();
    assert_eq!(points[0].start, 4);
    assert_eq!(word(&code, 4), 0xd28a_009e); // movz x30,#0x5004
    assert_eq!(word(&code, 8), 0xf2a2_469e); // movk x30,#0x1234,lsl #16
    let mut saved = Frame::new(Isa::A64);
    saved.pc = 0x7000;
    saved.exit = ExitKind::Call.encode(4);
    for point in points {
        for offset in (point.start..point.end).step_by(4) {
            let mut state = native(&saved, 0xa000_0000);
            state.gpr[30] = 0xdddd_eeee_0000_5004;
            let recovered = code.recover(offset, &state, &saved, false).unwrap();
            assert_eq!(recovered.pc, 0x7000);
            assert_eq!(recovered.gpr[30], start + 4);
        }
    }
}

#[test]
fn middle_guest_entry_returns_to_the_original_prologue_not_source_minimum() {
    let bytes: Vec<_> = [0x8b01_0000u32, 0x17ff_ffff]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
    let Scan::Complete(block) = Block::scan(0x1004, source, target().guest_a64()).unwrap() else {
        panic!("complete source")
    };
    let code = Compiler::compile_block(block, target()).unwrap();
    assert_eq!(code.source().start(), 0x1000);
    assert_eq!(code.entry(), 0x1004);
    // 跳转表与 Rust 入场都从代码起点进入，起点先跳到中部入口。
    assert_eq!(code.chain_offset(), Some(0));
    assert_eq!(branch_target(&code, 0), 8);
    let first = &code.state_points()[0];
    assert_eq!(
        (first.start, first.pc, first.layout, first.memory),
        (0, Pc::Guest(0x1004), 0, false)
    );
}

#[test]
fn a64_out_of_region_conditional_branches_use_far_exits_without_hot_fallthrough_jump() {
    // 依次验证 B.NE、CBZ、CBNZ、TBZ、TBNZ 跳往区域外目标后紧接 ADD X0, X0, #1; RET。
    let cases = [
        ("b.ne", 0x5400_0801u32, 0xff00_001fu32, 0x5400_0001u32),
        ("cbz", 0xb400_0800u32, 0xff00_001fu32, 0xb400_0000u32),
        ("cbnz", 0xb500_0800u32, 0xff00_001fu32, 0xb500_0000u32),
        ("tbz", 0x3608_0800u32, 0xfff8_001fu32, 0x3608_0000u32),
        ("tbnz", 0x3708_0800u32, 0xfff8_001fu32, 0x3708_0000u32),
    ];
    const ADD_X0_X0_1: u32 = 0x9100_0400;
    const RET: u32 = 0xd65f_03c0;
    for (name, branch, mask, expected) in cases {
        let code = artifact(0x1000, &[branch, ADD_X0_X0_1, RET]);
        // 热路径第 0 字为条件分支，第 1 字直接落到 ADD X0, X0, #1（无内联 B fallthrough）。
        assert_eq!(word(&code, 0) & mask, expected, "{name}: first word");
        assert_eq!(
            word(&code, 4),
            ADD_X0_X0_1,
            "{name}: fallthrough must follow immediately"
        );
        // 跳转目标（far_exit）在热路径之后，且对应单个 Branch 出口槽（无 8 字节尾部数据槽）。
        let [slot] = code.exit_slots() else {
            panic!(
                "{name}: expected one Branch exit slot: {:?}",
                code.exit_slots()
            );
        };
        let ExitSlotKind::Branch { vacant } = slot.kind else {
            panic!("{name}: expected Branch slot");
        };
        assert!(
            slot.offset > 4,
            "{name}: far exit must sit after fallthrough"
        );
        assert_eq!(branch_target(&code, slot.offset), vacant);
        assert_eq!(
            code.state_points().last().unwrap().end,
            code.code().len() as u32,
            "{name}: Branch slots must not emit trailing 8-byte data slots"
        );
    }

    // B.AL(14) 与 B.NV(15) 恒成立，不走 far_exits，也不发射死落空分支，原地直接是单条 B =>vacant。
    for (name, always) in [("b.al", 0x5400_080eu32), ("b.nv", 0x5400_080fu32)] {
        let code = artifact(0x1000, &[always]);
        let slot = code
            .exit_slots()
            .iter()
            .find(|slot| slot.pc == 0x1100)
            .expect("B.AL/B.NV target slot");
        assert_eq!(slot.offset, 0, "{name}: must emit B directly at offset 0");
        let ExitSlotKind::Branch { vacant } = slot.kind else {
            panic!("{name}: expected Branch slot");
        };
        assert_eq!(branch_target(&code, 0), vacant);
    }
}

#[test]
fn a64_far_exit_with_aliases_restores_recovery_on_taken_path_only() {
    // 3 次使用保留寄存器 x16 触发驻留别名（Aliases::RESIDENT_USES == 3）：
    // 条件跳转未命中时热路径直接执行 ADD x0, x0, #1；命中时转往产物末尾 far_exit，
    // 先 leave_aliases 再发射单条 B =>vacant。
    const ADD_X16_1: u32 = 0x9100_0610;
    const CBZ_X0_PLUS_100: u32 = 0xb400_0800;
    const ADD_X0_1: u32 = 0x9100_0400;
    const RET: u32 = 0xd65f_03c0;
    let words = [
        ADD_X16_1,
        ADD_X16_1,
        ADD_X16_1,
        CBZ_X0_PLUS_100,
        ADD_X0_1,
        RET,
    ];
    let code = artifact(0x1000, &words);
    // 确认 x16 确实建立了驻留别名。
    let alias_carrier = code
        .layouts()
        .iter()
        .find_map(|layout| {
            layout.bindings.iter().find_map(|binding| {
                (binding.register == crate::ir::Register::Gpr(16))
                    .then_some(binding.location)
                    .and_then(|loc| match loc {
                        crate::recovery::Location::Hardware(hw) => Some(hw),
                        _ => None,
                    })
            })
        })
        .expect("3 uses of x16 must allocate a resident GPR alias");

    // 0x100c 处 CBZ 的热路径恢复点只占 4 字节（无 complete_binary），紧接就是 ADD X0, X0, #1。
    let cbz_point = code
        .state_points()
        .iter()
        .find(|point| {
            point.pc == Pc::Guest(0x100c)
                && code.layouts()[point.layout as usize]
                    .complete_binary
                    .is_none()
        })
        .expect("cbz state point");
    assert_eq!(cbz_point.end - cbz_point.start, 4);
    let cbz_word = word(&code, cbz_point.start);
    assert_eq!(cbz_word & 0xff00_001f, 0xb400_0000);
    assert_eq!(
        word(&code, cbz_point.end),
        ADD_X0_1,
        "fallthrough ADD must immediately follow CBZ without inline leave_aliases"
    );

    // 解析 CBZ 目标偏移即 far_exit 入口，验证它在热路径之后、先执行 leave_aliases 再接 Branch 槽。
    let cbz_delta = ((((cbz_word >> 5) & 0x7ffff) << 13) as i32) >> 13;
    let far_entry = (i64::from(cbz_point.start) + i64::from(cbz_delta) * 4) as u32;
    let [slot] = code.exit_slots() else {
        panic!(
            "expected single far-exit branch slot: {:?}",
            code.exit_slots()
        );
    };
    let ExitSlotKind::Branch { vacant } = slot.kind else {
        panic!("expected Branch slot");
    };
    assert!(far_entry > cbz_point.end);
    assert!(slot.offset > far_entry, "leave_aliases precedes B =>vacant");
    assert_eq!(branch_target(&code, slot.offset), vacant);

    // 在 far_exit 首字打断应恢复到 0x100c，且从载体寄存器取回 x16 的最新值。
    let mut saved = Frame::new(Isa::A64);
    saved.gpr[16] = 0x1111;
    let mut state = native(&saved, 0);
    state.gpr[usize::from(alias_carrier)] = 0x9999;
    let recovered = code.recover(far_entry, &state, &saved, false).unwrap();
    assert_eq!((recovered.pc, recovered.gpr[16]), (0x100c, 0x9999));

    // Branch 槽本身处在已提交目标恢复点 Pc::TargetConstant(0x110c)、规范 bank (layout=0)。
    let far_exit_point = code
        .state_points()
        .iter()
        .find(|point| point.start <= slot.offset && slot.offset < point.end)
        .expect("branch slot state point");
    assert_eq!(
        (far_exit_point.pc, far_exit_point.layout),
        (Pc::TargetConstant(0x110c), 0)
    );
}
