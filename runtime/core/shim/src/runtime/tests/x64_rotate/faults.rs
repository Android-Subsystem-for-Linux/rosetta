use super::*;
use memory::encoding;

const SLOT: usize = 0x3000;

fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
    before.flags = flags;
    before.deferred = [0; 4];
    finish(before, length)
}

fn prepare_slot(fixture: &mut Fixture, slot: usize, width: usize) -> (Frame, Vec<u8>) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[3] = slot as u64;
    before.flags = 0xed7;
    let mut memory = fixture.bytes();
    write_slot(&mut memory, slot, DATA, width);
    fixture.write_bytes(0, &memory);
    (before, memory)
}

fn retry_slot(
    fixture: &mut Fixture,
    before: &Frame,
    kind: RotateKind,
    slot: usize,
    width: usize,
    count: u8,
    length: usize,
) -> (Frame, Vec<u8>) {
    let retry = DATA ^ 0xffff;
    let mut memory = fixture.bytes();
    write_slot(&mut memory, slot, retry, width);
    fixture.write_bytes(0, &memory);
    let (result, flags) = rotate(kind, width, retry, u64::from(count), before.flags);
    write_slot(&mut memory, slot, result, width);
    (expected(before.clone(), flags, length), memory)
}

#[test]
fn memory_load_faults_include_zero_count_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [1, 2, 4, 8] {
            for count in [0, 1] {
                let mut code_bytes = encoding(kind, width, false);
                code_bytes.push(count);
                let code = fixture.code(PC, &code_bytes);
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::load(SLOT, width, page, "rotate-load"),
                        |fixture| prepare_slot(fixture, SLOT, width),
                        |fixture, before| {
                            retry_slot(fixture, before, kind, SLOT, width, count, code_bytes.len())
                        },
                    );
                }
            }
        }
    }
}

#[test]
fn zero_count_memory_rotate_does_not_require_write_permission() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [1, 2, 4, 8] {
            let mut code_bytes = encoding(kind, width, false);
            code_bytes.push(0);
            let code = fixture.code(PC, &code_bytes);
            let guard = Guard::new(&mut fixture.memory, SLOT, FaultPage::ReadOnly);
            let (before, mut memory) = prepare_slot(&mut fixture, SLOT, width);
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
#[ignore = "Android LSE: ./gradlew device --args='shim -- x64_rotate::faults::lse --ignored'"]
fn lse_memory_write_faults_preserve_old_memory_and_allow_retry() {
    assert!(Arena::host_features().lse(), "LSE device required");
    write_matrix(true);
}

fn write_matrix(lse: bool) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in KINDS {
        for width in [1, 2, 4, 8] {
            let mut code_bytes = encoding(kind, width, false);
            code_bytes.push(1);
            let code =
                fixture.publish(Fixture::artifact(PC, &code_bytes, Fixture::x64_target(lse)));
            for (slot, protected) in write_positions_at(SLOT, width) {
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::write(slot, protected, width, "rotate-store"),
                    |fixture| prepare_slot(fixture, slot, width),
                    |fixture, before| {
                        retry_slot(fixture, before, kind, slot, width, 1, code_bytes.len())
                    },
                );
                count += 1;
            }
        }
    }
    eprintln!("x64 memory rotate destination lse={lse}: {count} exact faults and retries");
}
