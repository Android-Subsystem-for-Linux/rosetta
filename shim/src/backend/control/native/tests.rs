//! 纯产物验证：资格、出口查表与冷出口路由和 Call 的精确 LR 提交。
mod fold;
mod lookup;

use crate::{
    backend::{Artifact, Compiler},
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

/// 出口查表的首字：常数目标读出口槽 `LDR x17, slot`，寄存器目标先取查找缓存项号，
/// Frame 目标先读 Frame.pc。
fn lookup_start(word: u32) -> bool {
    word & 0xff00_001f == 0x5800_0011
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
        let table_at = words.iter().position(|&word| lookup_start(word));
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
