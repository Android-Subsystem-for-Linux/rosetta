use super::*;
use crate::runtime::execution::X64_SOFTWARE_GP_ESR;
use crate::{
    runtime::tests::{
        context_faults::native::{self, Access},
        x64_fixture::guard::{FaultPage, Guard},
    },
    target::X64AddressWidth,
};

#[test]
fn target_slot_faults_preserve_current_registers_and_can_retry() {
    for name in ["add-memory", "cross-page-slot"] {
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            let case = Case::all()
                .into_iter()
                .find(|case| case.name == name)
                .unwrap();
            target_slot_fault(&case, page);
        }
    }
}

fn target_slot_fault(case: &Case, page: FaultPage) {
    let mut fixture = Fixture::new(128 * 1024);
    let code = fixture.code(PC, &case.bytes());
    let tail = fixture.code(case.jump_pc(), case.jump);
    let guard = Guard::new(&mut fixture.memory, 0x4000, page);
    let before = case.prepare(&mut fixture);
    let slot = case.slot.unwrap();
    let mut memory = fixture.bytes();
    guard.arm(&mut fixture.memory);
    let mappings = guard.mappings(&fixture.memory);
    let mut actual = before.clone();
    let stop = fixture.execute(&code, &mut actual);
    // SAFETY: 本串行测试持有完整跨页映射，原生读取只用于独立核对真实内存故障。
    let reference =
        unsafe { native::reference(Access::Load, (fixture.memory.base() + slot) as *mut u8, 0) }
            .unwrap();
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("{} {page:?}: {stop:?}", case.name)
    };
    guard.check(&fault, &reference, slot, 8, case.name, &mappings);
    assert_eq!(actual, case.before_jump(&before));
    assert_eq!(fixture.bytes(), memory);
    fixture.write(slot, DESTINATION);
    assert_eq!(
        fixture.execute(&tail, &mut actual),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(actual, case.jumped(&before));
}

#[test]
fn register_and_loaded_targets_use_the_declared_canonical_address_width() {
    let mut fixture = Fixture::new(128 * 1024);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let edge = 1u64 << (width.bits() - 1);
        let high = 0u64.wrapping_sub(edge);
        for (bytes, memory) in [(&[0xff, 0xe0][..], false), (&[0xff, 0x20][..], true)] {
            let code = fixture.publish(Fixture::artifact(
                PC,
                bytes,
                target().with_x64_address_width(width),
            ));
            for (destination, valid) in [
                (edge - 1, true),
                (high, true),
                (edge, false),
                (high - 1, false),
            ] {
                let mut actual = fixture.state(PC, STACK);
                actual.gpr[0] = if memory { 0x4000 } else { destination };
                fixture.write(0x4000, destination);
                let mut expected = actual.clone();
                if valid {
                    expected.pc = destination;
                    expected.exit = ExitKind::Jump.encode(bytes.len() as u8);
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Jump)
                    );
                } else {
                    expected.exit = ExitKind::X64GeneralProtection.encode(bytes.len() as u8);
                    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                        panic!("{width:?} target={destination:#x}")
                    };
                    assert_eq!(
                        (fault.signal(), fault.code(), fault.address()),
                        (libc::SIGSEGV, libc::SI_KERNEL, 0)
                    );
                    assert_eq!(
                        (fault.native_pc, fault.syndrome),
                        (None, Some(X64_SOFTWARE_GP_ESR))
                    );
                }
                assert_eq!(
                    actual, expected,
                    "{width:?} target={destination:#x} memory={memory}"
                );
            }
        }
    }
}

#[test]
fn relative_jump_checks_the_taken_target_only() {
    let mut fixture = Fixture::new(128 * 1024);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let edge = 1u64 << (width.bits() - 1);
        let pc = edge - 4;
        for (bytes, flags, taken) in [
            (&[0xeb, 2][..], 0x202, true),
            (&[0x74, 2][..], 0x202, false),
            (&[0x74, 2][..], 0x242, true),
        ] {
            let code = fixture.publish(Fixture::artifact(
                pc,
                bytes,
                target().with_x64_address_width(width),
            ));
            let mut actual = fixture.state(pc, STACK);
            actual.flags = flags;
            let mut expected = actual.clone();
            if taken {
                expected.exit = ExitKind::X64GeneralProtection.encode(2);
                let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                    panic!("expected target #GP")
                };
                assert_eq!(
                    (fault.signal(), fault.code(), fault.address()),
                    (libc::SIGSEGV, libc::SI_KERNEL, 0)
                );
                assert_eq!(fault.native_pc, None);
            } else {
                expected.pc = pc + 2;
                expected.exit = ExitKind::Fallthrough.encode(0);
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
            }
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn memory_address_faults_use_ss_only_for_stack_bases() {
    let mut fixture = Fixture::new(128 * 1024);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let edge = 1u64 << (width.bits() - 1);
        let high = 0u64.wrapping_sub(edge);
        for (bytes, register, kind) in [
            (&[0xff, 0x20][..], 0, ExitKind::X64GeneralProtection),
            (&[0xff, 0x24, 0x24][..], 4, ExitKind::X64StackFault),
            (&[0xff, 0x65, 0][..], 5, ExitKind::X64StackFault),
        ] {
            let code = fixture.publish(Fixture::artifact(
                PC,
                bytes,
                target().with_x64_address_width(width),
            ));
            for address in [edge, edge - 4, high - 4] {
                let mut actual = fixture.state(PC, STACK);
                actual.gpr[register] = address;
                let mut expected = actual.clone();
                expected.exit = kind.encode(bytes.len() as u8);
                let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                    panic!("{width:?} {kind:?} address={address:#x}")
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
                assert_eq!(actual, expected);
            }
        }
    }
}

#[test]
fn static_noncanonical_slots_do_not_fall_through_after_the_fault_exit() {
    let mut fixture = Fixture::new(128 * 1024);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let edge = 1u64 << (width.bits() - 1);
        for (pc, displacement) in [
            (edge - 8, 2i32),
            (edge - 8, -2),
            (0u64.wrapping_sub(edge), -10),
        ] {
            let mut bytes = vec![0xff, 0x25];
            bytes.extend(displacement.to_le_bytes());
            let artifact = Fixture::artifact(pc, &bytes, target().with_x64_address_width(width));
            assert!(artifact.state_points().iter().all(|point| !point.memory));
            let code = fixture.publish(artifact);
            let mut actual = fixture.state(pc, STACK);
            let mut expected = actual.clone();
            expected.exit = ExitKind::X64GeneralProtection.encode(6);
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("{width:?} pc={pc:#x} displacement={displacement}")
            };
            assert_eq!(
                (fault.signal(), fault.code(), fault.address()),
                (libc::SIGSEGV, libc::SI_KERNEL, 0)
            );
            assert_eq!(
                (fault.native_pc, fault.syndrome),
                (None, Some(X64_SOFTWARE_GP_ESR))
            );
            assert_eq!(actual, expected);
        }
    }
}
