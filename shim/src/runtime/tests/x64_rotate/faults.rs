use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use memory::encoding;

const SLOT: usize = 0x3000;

fn bytes(value: u64, width: usize) -> Vec<u8> {
    value.to_le_bytes()[..width].to_vec()
}

fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
    before.flags = flags;
    before.deferred = [0; 4];
    finish(before, length)
}

#[test]
fn memory_load_faults_include_zero_count_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            for count in [0, 1] {
                let mut code_bytes = encoding(kind, width, false);
                code_bytes.push(count);
                let code = fixture.code(PC, &code_bytes);
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    let guard = Guard::new(&mut fixture.memory, SLOT, page);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    before.flags = 0xed7;
                    let mut memory = fixture.bytes();
                    memory[SLOT..SLOT + width].copy_from_slice(&bytes(DATA, width));
                    fixture.write_bytes(0, &memory);
                    guard.arm(&mut fixture.memory);
                    let maps = guard.mappings(&fixture.memory);
                    let mut state = before.clone();
                    let stop = fixture.execute(&code, &mut state);
                    // SAFETY: The protected mapping remains owned by the serial fixture.
                    let reference = unsafe {
                        native::reference(
                            Access::Load,
                            (fixture.memory.base() + SLOT as u64) as *mut u8,
                            0,
                        )
                    }
                    .unwrap();
                    guard.restore(&mut fixture.memory, &mut memory);
                    let Stop::Fault(fault) = stop else {
                        panic!("{kind:?} width={width} count={count}: {stop:?}")
                    };
                    guard.check(&fault, &reference, SLOT as u64, width, "rotate-load", &maps);
                    assert_eq!(state, before);
                    assert_eq!(fixture.bytes(), memory);
                    let retry = DATA ^ 0xffff;
                    memory[SLOT..SLOT + width].copy_from_slice(&bytes(retry, width));
                    fixture.write_bytes(0, &memory);
                    let (result, flags) =
                        rotate(kind, width, retry, u64::from(count), before.flags);
                    let after = expected(before, flags, code_bytes.len());
                    memory[SLOT..SLOT + width].copy_from_slice(&bytes(result, width));
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), memory);
                }
            }
        }
    }
}

#[test]
fn zero_count_memory_rotate_does_not_require_write_permission() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            let mut code_bytes = encoding(kind, width, false);
            code_bytes.push(0);
            let code = fixture.code(PC, &code_bytes);
            let guard = Guard::new(&mut fixture.memory, SLOT, FaultPage::ReadOnly);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = SLOT as u64;
            before.flags = 0xed7;
            let mut memory = fixture.bytes();
            memory[SLOT..SLOT + width].copy_from_slice(&bytes(DATA, width));
            fixture.write_bytes(0, &memory);
            guard.arm(&mut fixture.memory);
            let mut state = before.clone();
            let stop = fixture.execute(&code, &mut state);
            guard.restore(&mut fixture.memory, &mut memory);
            assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
            assert_eq!(state, finish(before, code_bytes.len()));
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn exclusive_memory_write_faults_preserve_old_memory_and_allow_retry() {
    write_matrix(false);
}

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_rotate::faults::lse --ignored"]
fn lse_memory_write_faults_preserve_old_memory_and_allow_retry() {
    assert!(Arena::host_features().lse(), "LSE device required");
    write_matrix(true);
}

fn write_matrix(lse: bool) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            let mut code_bytes = encoding(kind, width, false);
            code_bytes.push(1);
            let code =
                fixture.publish(Fixture::artifact(PC, &code_bytes, Fixture::x64_target(lse)));
            let mut positions = vec![(0x3180, 0x3000)];
            for prefix in 1..width {
                positions.extend([(0x4000 - prefix, 0x3000), (0x4000 - prefix, 0x4000)]);
            }
            for (slot, protected) in positions {
                let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                let mut before = fixture.state(PC, STACK);
                before.gpr[3] = slot as u64;
                before.flags = 0xed7;
                let mut memory = fixture.bytes();
                memory[slot..slot + width].copy_from_slice(&bytes(DATA, width));
                fixture.write_bytes(0, &memory);
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                let reference = guard.write_fault_reference(&fixture.memory, slot as u64);
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("{kind:?} width={width} slot={slot:#x}: {stop:?}")
                };
                guard.check(
                    &fault,
                    &reference,
                    slot as u64,
                    width,
                    "rotate-store",
                    &maps,
                );
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory, "partial memory rotate");
                let retry = DATA ^ 0xffff;
                memory[slot..slot + width].copy_from_slice(&bytes(retry, width));
                fixture.write_bytes(0, &memory);
                let (result, flags) = rotate(kind, width, retry, 1, before.flags);
                let after = expected(before, flags, code_bytes.len());
                memory[slot..slot + width].copy_from_slice(&bytes(result, width));
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, after);
                assert_eq!(fixture.bytes(), memory);
                count += 1;
            }
        }
    }
    eprintln!("x64 memory rotate destination lse={lse}: {count} exact faults and retries");
}
