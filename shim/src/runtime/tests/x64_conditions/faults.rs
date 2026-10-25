use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

#[test]
fn cmov_memory_faults_for_both_condition_values_and_preserves_destination() {
    for width in [2, 4, 8] {
        for kind in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            for condition_flags in [0, 0x40] {
                cmov_fault(width, kind, condition_flags);
            }
        }
    }
}

fn cmov_fault(width: usize, kind: FaultPage, condition_flags: u64) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut bytes = match width {
        2 => vec![0x66],
        4 => vec![],
        _ => vec![0x48],
    };
    bytes.extend([0x0f, 0x44, 0x01]);
    let code = fixture.code(PC, &bytes);
    let mut before = fixture.state(PC, STACK);
    before.flags = condition_flags;
    before.gpr[0] = DATA;
    before.gpr[1] = 0x3000;
    let guard = Guard::new(&mut fixture.memory, 0x3000, kind);
    fixture.write(0x3000, SOURCE);
    let mut memory = fixture.bytes();
    guard.arm(&mut fixture.memory);
    let maps = guard.mappings(&fixture.memory);
    let mut state = before.clone();
    let stop = fixture.execute(&code, &mut state);
    // SAFETY: 本串行测试持有此真实受保护映射；原生探针只用于核对宿主故障信息。
    let reference =
        unsafe { native::reference(Access::Load, (fixture.memory.base() + 0x3000) as *mut u8, 0) }
            .unwrap();
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("CMOV width={width} flags={condition_flags:#x} guard={kind:?}: {stop:?}")
    };
    guard.check(&fault, &reference, 0x3000, width, "cmov-load", &maps);
    assert_eq!(state, before);
    assert_eq!(fixture.bytes(), memory);
    fixture.write(0x3000, SOURCE);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = before;
    let value = if condition_flags == 0 { DATA } else { SOURCE };
    if width == 4 {
        expected.gpr[0] = u64::from(value as u32);
    } else {
        write_width(&mut expected, 0, value, width);
    }
    assert_eq!(state, finish(expected, bytes.len()));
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
