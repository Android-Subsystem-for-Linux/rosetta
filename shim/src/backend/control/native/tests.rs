//! 纯产物验证：资格、原始冷出口路由和 Call 的精确 LR 提交。
mod prefix;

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
fn only_ordinary_a64_without_deferred_edges_has_a_native_prefix() {
    let ordinary = artifact(0x1000, &[0x8b01_0000]);
    assert!(ordinary.chain_offset().is_some());
    let x64 = Compiler::compile(
        Source::new(Isa::X64, 0x1000, &[0x90][..]).unwrap(),
        target(),
    )
    .unwrap();
    assert_eq!(x64.chain_offset(), None);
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
    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    ))]
    assert_eq!(
        ordinary
            .with_trap(ordinary.chain_offset().unwrap() as usize)
            .chain_offset(),
        ordinary.chain_offset()
    );
}

#[test]
fn control_edges_chain_but_syscall_ic_isb_keep_the_real_stop() {
    for (instruction, chain) in [
        (0x1400_0004, true),
        (0x9400_0004, true),
        (0xd65f_03c0, true),
        (0xd400_0001, false),
        (0xd503_3fdf, false),
        (0xd50b_7520, false),
    ] {
        let code = artifact(0x1000, &[instruction]);
        let prefix = code.chain_offset().unwrap();
        let first = code
            .state_points()
            .iter()
            .filter(|point| point.pc == Pc::Exit)
            .flat_map(|point| (point.start..point.end).step_by(4))
            .find(|&offset| word(&code, offset) & 0xfc00_0000 == 0x1400_0000)
            .unwrap();
        assert_eq!(
            branch_target(&code, first),
            prefix - if chain { 28 } else { 8 },
            "{instruction:08x}"
        );
        assert_eq!(word(&code, prefix - 8), ldr(17, 28, Frame::ENTRY));
        assert_eq!(word(&code, prefix - 4), 0xd61f_0220);
    }
    let code = artifact(0x1000, &[0x8b01_0000]);
    let prefix = code.chain_offset().unwrap();
    let last_body = code
        .state_points()
        .iter()
        .filter(|point| point.pc == Pc::Exit)
        .flat_map(|point| (point.start..point.end).step_by(4))
        .find(|&offset| offset < prefix - 28 && word(&code, offset) & 0xfc00_0000 == 0x1400_0000)
        .unwrap();
    assert_eq!(branch_target(&code, last_body), prefix - 28);
}

#[test]
fn blr_x30_captures_the_old_lr_before_partial_new_lr_materialization() {
    let start = 0x1234_5000;
    let code = artifact(start, &[0xd63f_03c0]);
    let store_pc_from_x30 = 0xf900_0000 | ((Frame::PC / 8) << 10) | (28 << 5) | 30;
    assert_eq!(word(&code, 0), store_pc_from_x30);
    let points: Vec<_> = code
        .state_points()
        .iter()
        .filter(|point| point.pc == Pc::Target)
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
    let prefix = code.chain_offset().unwrap();
    assert_eq!(branch_target(&code, prefix + 16), 0);
    assert_eq!(branch_target(&code, 0), 8);
    assert!(
        code.state_points()
            .iter()
            .filter(|point| point.start >= prefix)
            .all(|point| point.pc == Pc::Guest(0x1004) && point.layout == 0 && !point.memory)
    );
}
