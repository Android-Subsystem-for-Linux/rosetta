use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

#[test]
fn true_cmov_memory_faults_preserve_destination_and_false_cmov_never_reads() {
    let mut fixture = Fixture::new(CAPACITY);
    for condition_flags in [0, 0x40] {
        let code = fixture.code(PC, &[0x0f, 0x44, 0x01]);
        let mut before = fixture.state(PC, STACK);
        before.flags = condition_flags;
        before.gpr[0] = DATA;
        before.gpr[1] = 0x3000;
        let mut memory = fixture.bytes();
        memory[0x3000..0x3004].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        fixture.write_bytes(0, &memory);
        let guard = Guard::new(&mut fixture.memory, 0x3000, FaultPage::NoAccess);
        guard.arm(&mut fixture.memory);
        let maps = guard.mappings(&fixture.memory);
        let mut state = before.clone();
        let stop = fixture.execute(&code, &mut state);
        if condition_flags == 0 {
            assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
            guard.restore(&mut fixture.memory, &mut memory);
            assert_eq!(state, finish(before, 3));
            assert_eq!(fixture.bytes(), memory);
            continue;
        }
        // SAFETY: The protected source is retained and the serial test owns the oracle.
        let reference = unsafe {
            native::reference(Access::Load, (fixture.memory.base() + 0x3000) as *mut u8, 0)
        }
        .unwrap();
        guard.restore(&mut fixture.memory, &mut memory);
        let Stop::Fault(fault) = stop else {
            panic!("true CMOV did not fault")
        };
        guard.check(&fault, &reference, 0x3000, 4, "cmov-true-load", &maps);
        assert_eq!(state, before);
        assert_eq!(fixture.bytes(), memory);
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        let mut expected = before;
        expected.gpr[0] = 0x1234_5678;
        assert_eq!(state, finish(expected, 3));
    }
}

#[test]
fn setcc_memory_write_faults_preserve_old_memory_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        FaultPage::ReadOnly,
        FaultPage::NoAccess,
        FaultPage::EndOfFile,
    ] {
        let code = fixture.code(PC, &[0x0f, 0x94, 0x01]);
        let guard = Guard::new(&mut fixture.memory, 0x3000, kind);
        let mut before = fixture.state(PC, STACK);
        before.flags = 0x40;
        before.gpr[0] = DATA;
        before.gpr[1] = 0x3000;
        let mut memory = fixture.bytes();
        memory[0x3000] = 0xa5;
        fixture.write_bytes(0, &memory);
        guard.arm(&mut fixture.memory);
        let maps = guard.mappings(&fixture.memory);
        let mut state = before.clone();
        let stop = fixture.execute(&code, &mut state);
        let reference = guard.write_fault_reference(&fixture.memory, 0x3000);
        guard.restore(&mut fixture.memory, &mut memory);
        let Stop::Fault(fault) = stop else {
            panic!("SETcc did not fault: {kind:?}")
        };
        guard.check(&fault, &reference, 0x3000, 1, "setcc-store", &maps);
        assert_eq!(state, before);
        assert_eq!(fixture.bytes(), memory);
        memory[0x3000] = 1;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, finish(before, 3));
        assert_eq!(fixture.bytes(), memory);
    }
}
