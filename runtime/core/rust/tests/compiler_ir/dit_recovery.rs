//! DIT 恢复策略的纯验证；实际托管执行及宿主恢复仍须独立设备验收。

use shim::{
    backend::Compiler,
    ir::{Binary, Flags, Register, Value, Width},
    recovery::{BinaryCompletion, Layout, NativeState, Pc},
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target},
};

fn targets() -> [Target; 3] {
    [(false, false), (true, false), (true, true)].map(|(native, guest)| {
        Target::new(
            A64Features::new(native, false),
            A64Features::new(guest, false),
        )
        .unwrap()
    })
}

fn native(saved: &Frame, flags: u64) -> NativeState {
    NativeState {
        gpr: saved.gpr,
        sp: 0,
        pc: 0,
        flags,
        q: saved.q,
        fpcr: saved.fpcr,
        fpsr: saved.fpsr,
        syndrome: None,
    }
}

fn assert_pstate(actual: &Frame, saved: &Frame, host: u64, target: Target, nzcv: u64) {
    assert_eq!(actual.flags & Frame::NZCV_MASK, nzcv);
    assert_eq!(
        actual.flags & Frame::DIT_MASK,
        if target.guest_a64().dit() {
            host & Frame::DIT_MASK
        } else {
            saved.flags & Frame::DIT_MASK
        }
    );
    let opaque = !(Frame::NZCV_MASK | Frame::DIT_MASK);
    assert_eq!(actual.flags & opaque, saved.flags & opaque);
}

fn binary(kind: Binary, width: Width, flags: Flags) -> Layout {
    Layout {
        bindings: Vec::new(),
        complete_binary: Some(Box::new(BinaryCompletion {
            kind,
            destination: Some(Register::Gpr(0)),
            left: Value::Register(Register::Gpr(1)).into(),
            right: Value::Immediate(1).into(),
            width,
            flags,
        })),
        ..Layout::default()
    }
}

#[test]
fn the_managed_mask_follows_the_guest_commitment_not_native_availability() {
    assert_eq!(Frame::DIT_MASK, 1 << 24);
    let [absent, native_only, guest] = targets();
    assert_eq!(absent.a64_pstate_mask(), Frame::NZCV_MASK);
    assert_eq!(native_only.a64_pstate_mask(), Frame::NZCV_MASK);
    assert_eq!(guest.a64_pstate_mask(), Frame::NZCV_MASK | Frame::DIT_MASK);
}

#[test]
fn ordinary_recovery_imports_current_dit_only_when_managed_and_keeps_other_guest_bits() {
    let opaque = !(Frame::NZCV_MASK | Frame::DIT_MASK);
    for target in targets() {
        for entry in [0, Frame::DIT_MASK] {
            for current in [0, Frame::DIT_MASK] {
                for old in [0, opaque] {
                    for nzcv in 0u64..16 {
                        let mut saved = Frame::new(Isa::A64);
                        saved.flags = old | entry | 0x5000_0000;
                        let host = (!old & opaque) | current | (nzcv << 28);
                        let result = Layout::default()
                            .recover(Pc::Guest(0x1004), &native(&saved, host), &saved, target)
                            .unwrap();
                        assert_pstate(&result, &saved, host, target, nzcv << 28);
                    }
                }
            }
        }
    }
}

#[test]
fn word_and_double_binary_completion_keeps_current_dit_when_recomputing_nzcv() {
    for (kind, width, left, value, calculated) in [
        (Binary::Add, Width::Word, 0xffff_ffff, 0, 0x6000_0000),
        (Binary::Add, Width::Double, u64::MAX, 0, 0x6000_0000),
        (
            Binary::Add,
            Width::Word,
            0x7fff_ffff,
            0x8000_0000,
            0x9000_0000,
        ),
        (
            Binary::Add,
            Width::Double,
            0x7fff_ffff_ffff_ffff,
            0x8000_0000_0000_0000,
            0x9000_0000,
        ),
        (Binary::Sub, Width::Word, 0, 0xffff_ffff, 0x8000_0000),
        (
            Binary::Sub,
            Width::Double,
            0x8000_0000_0000_0000,
            0x7fff_ffff_ffff_ffff,
            0x3000_0000,
        ),
    ] {
        for target in targets() {
            for entry in [0, Frame::DIT_MASK] {
                for current in [0, Frame::DIT_MASK] {
                    let mut saved = Frame::new(Isa::A64);
                    saved.flags = 0x8420_0c21_0020_0080 | entry | 0x5000_0000;
                    saved.gpr[1] = left;
                    let host = !saved.flags & !(Frame::NZCV_MASK | Frame::DIT_MASK)
                        | current
                        | 0xa000_0000;
                    for flags in [Flags::Preserve, Flags::A64] {
                        let result = binary(kind, width, flags)
                            .recover(Pc::Guest(0x1004), &native(&saved, host), &saved, target)
                            .unwrap();
                        let nzcv = if flags == Flags::A64 {
                            calculated
                        } else {
                            0xa000_0000
                        };
                        assert_pstate(&result, &saved, host, target, nzcv);
                        assert_eq!(result.gpr[0], value);
                        assert_eq!(result.pc, 0x1004);
                    }
                }
            }
        }
    }
}

#[test]
fn artifact_passes_its_only_target_to_recovery_instead_of_assuming_a_default_mask() {
    let source = Source::new(Isa::A64, 0x1000, &0xaa01_03e0u32.to_le_bytes()[..]).unwrap();
    for target in targets() {
        let artifact = Compiler::compile(source.clone(), target).unwrap();
        assert_eq!(artifact.target(), target);
        let saved = Frame::new(Isa::A64);
        let host = Frame::DIT_MASK | 0x9000_0000 | 0x8420_0000_0000_0000;
        let result = artifact
            .recover(
                artifact.state_points()[0].start,
                &native(&saved, host),
                &saved,
                false,
            )
            .unwrap();
        assert_pstate(&result, &saved, host, target, 0x9000_0000);
    }
}

#[test]
fn all_x64_flag_paths_ignore_the_a64_dit_mask_and_native_pstate() {
    for target in targets() {
        for current in [0, Frame::DIT_MASK] {
            let mut saved = Frame::new(Isa::X64);
            saved.flags = 0x0100_0202;
            let mut host = native(&saved, current | !Frame::DIT_MASK);
            host.gpr[19..23].copy_from_slice(&[u64::MAX, 1, 0, 25]);
            let result = Layout::default()
                .recover(Pc::Guest(0x1004), &host, &saved, target)
                .unwrap();
            assert_eq!(result.flags, 0x0100_0257);
            for flags in [Flags::Preserve, Flags::X64] {
                for width in [Width::Word, Width::Double] {
                    host.gpr[1] = if flags == Flags::Preserve {
                        7
                    } else {
                        u64::MAX
                    };
                    let result = binary(Binary::Add, width, flags)
                        .recover(Pc::Guest(0x1004), &host, &saved, target)
                        .unwrap();
                    assert_eq!(result.flags, 0x0100_0257);
                    assert_eq!(result.gpr[0], if flags == Flags::Preserve { 8 } else { 0 });
                    assert_eq!(result.deferred, [0; 4]);
                }
            }
        }
    }
}
