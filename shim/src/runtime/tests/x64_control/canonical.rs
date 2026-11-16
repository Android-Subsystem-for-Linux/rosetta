use super::*;
use crate::runtime::execution::X64_SOFTWARE_GP_ESR;
use crate::target::X64AddressWidth;

fn code(fixture: &mut Fixture, bytes: &[u8], width: X64AddressWidth) -> Arc<Executable> {
    let artifact = Compiler::compile(
        Source::new(Isa::X64, PC, bytes).unwrap(),
        target().with_x64_address_width(width),
    )
    .unwrap();
    capture(&artifact);
    fixture.publish(artifact)
}

fn fault(fixture: &mut Fixture, code: &Executable, before: &Frame, kind: ExitKind, length: u8) {
    let mut state = before.clone();
    let memory = fixture.bytes();
    let Stop::Fault(fault) = fixture.execute(code, &mut state) else {
        panic!(
            "expected {kind:?} for RAX={:#x} RSP={:#x}",
            before.gpr[0], before.gpr[4]
        );
    };
    assert_eq!(
        (fault.signal(), fault.code(), fault.address()),
        (libc::SIGSEGV, libc::SI_KERNEL, 0)
    );
    assert_eq!(
        (fault.native_pc, fault.syndrome),
        (
            None,
            (kind == ExitKind::X64GeneralProtection).then_some(X64_SOFTWARE_GP_ESR)
        )
    );
    assert_eq!(state, Fixture::boundary(before.clone(), kind, length));
    assert_eq!(fixture.bytes(), memory);
}

#[test]
fn privileged_halt_and_port_input_fault_before_committing() {
    let mut fixture = Fixture::new(65536);
    for bytes in [
        &[0xf4][..],       // HLT
        &[0xec][..],       // IN AL, DX
        &[0x66, 0xed][..], // IN AX, DX
        &[0xed][..],       // IN EAX, DX
        &[0xe4, 0x80][..], // IN AL, imm8
        &[0xe5, 0x80][..], // IN EAX, imm8
    ] {
        let code = code(&mut fixture, bytes, X64AddressWidth::Bits48);
        let before = fixture.state(PC, STACK);
        fault(
            &mut fixture,
            &code,
            &before,
            ExitKind::X64GeneralProtection,
            bytes.len() as u8,
        );
    }
}

#[test]
fn both_guest_address_widths_distinguish_canonical_call_and_ret_targets() {
    let mut fixture = Fixture::new(65536);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let low_end = 1u64 << (width.bits() - 1);
        let high_start = 0u64.wrapping_sub(low_end);
        for (bytes, kind) in [
            (&[0xff, 0xd0][..], ExitKind::Call),
            (&[0xc3][..], ExitKind::Return),
        ] {
            let code = code(&mut fixture, bytes, width);
            for (name, target, valid) in [
                ("last-low", low_end - 1, true),
                ("first-high", high_start, true),
                ("first-hole", low_end, false),
                ("last-hole", high_start - 1, false),
            ] {
                fixture.write(STACK - 8, MARKER);
                fixture.write(STACK, target);
                let mut state = fixture.state(PC, STACK);
                state.gpr[0] = target;
                if !valid {
                    fault(
                        &mut fixture,
                        &code,
                        &state,
                        ExitKind::X64GeneralProtection,
                        bytes.len() as u8,
                    );
                    continue;
                }
                let expected = if kind == ExitKind::Call {
                    Fixture::called(&state, target)
                } else {
                    Fixture::returned(&state, target, 0)
                };
                assert_eq!(fixture.execute(&code, &mut state), Stop::Boundary(kind));
                assert_eq!(
                    state,
                    Fixture::boundary(expected, kind, bytes.len() as u8),
                    "{width:?} {kind:?} {name}"
                );
            }
        }
    }
}

#[test]
fn constant_memory_calls_check_static_slots_and_loaded_dynamic_targets() {
    let mut fixture = Fixture::new(65536);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let edge = 1u64 << (width.bits() - 1);
        for (pc, displacement) in [
            (edge - 8, 2i32),
            (edge - 8, -2),
            (0u64.wrapping_sub(edge), -10),
        ] {
            let mut bytes = vec![0xff, 0x15];
            bytes.extend(displacement.to_le_bytes());
            let artifact = Fixture::artifact(pc, &bytes, target().with_x64_address_width(width));
            let code = fixture.publish(artifact);
            let before = fixture.state(pc, STACK);
            fault(
                &mut fixture,
                &code,
                &before,
                ExitKind::X64GeneralProtection,
                6,
            );
        }
        let case = CallCase::rip_relative();
        let code = code(&mut fixture, &case.bytes, width);
        let before = fixture.prepare(&case);
        fixture.write(case.memory.unwrap().0, edge);
        fault(
            &mut fixture,
            &code,
            &before,
            ExitKind::X64GeneralProtection,
            6,
        );
    }
}
