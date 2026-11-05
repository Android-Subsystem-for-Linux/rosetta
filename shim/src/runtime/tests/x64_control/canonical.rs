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
    let signal = if kind == ExitKind::X64StackFault {
        libc::SIGBUS
    } else {
        libc::SIGSEGV
    };
    assert_eq!(
        (fault.signal(), fault.code(), fault.address()),
        (signal, libc::SI_KERNEL, 0)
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
fn noncanonical_stack_slots_and_memory_targets_are_checked_before_host_access() {
    let mut fixture = Fixture::new(65536);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let edge = 1u64 << (width.bits() - 1);
        let high = 0u64.wrapping_sub(edge);
        let call = code(&mut fixture, &[0xff, 0xd0], width);
        let indirect = code(&mut fixture, &[0xff, 0x10], width);
        let ret = code(&mut fixture, &[0xc3], width);
        // 只检查起始地址：跨过用户半区顶端的访问不在 guest 窗口内，不另行判定。
        for address in [edge, high - 4] {
            let mut before = fixture.state(PC, STACK);
            before.gpr[0] = 0x4321;
            before.gpr[4] = address.wrapping_add(8);
            fault(&mut fixture, &call, &before, ExitKind::X64StackFault, 2);
            before.gpr[4] = address;
            fault(&mut fixture, &ret, &before, ExitKind::X64StackFault, 1);
            before.gpr[4] = STACK;
            before.gpr[0] = address;
            fault(
                &mut fixture,
                &indirect,
                &before,
                ExitKind::X64GeneralProtection,
                2,
            );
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
