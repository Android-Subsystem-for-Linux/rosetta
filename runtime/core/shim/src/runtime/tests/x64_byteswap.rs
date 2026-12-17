//! BSWAP/MOVBE 的字节序、内存故障与精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    encode::legacy,
    finish,
    guard::{FaultCase, FaultPage, write_positions},
    write_width,
};
use super::*;

const PC: u64 = 0x5800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x6000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x80,
    0x1234,
    0xdead_beef,
    0x8000_0000_0000_0000,
    u64::MAX,
];

fn reversed(value: u64, width: usize) -> Vec<u8> {
    let mut bytes = value.to_le_bytes()[..width].to_vec();
    bytes.reverse();
    bytes
}

fn reversed_value(value: u64, width: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes[..width].copy_from_slice(&reversed(value, width));
    u64::from_le_bytes(bytes)
}

fn movbe(width: usize, store: bool) -> Vec<u8> {
    legacy(
        false,
        width,
        &[0x0f, 0x38, if store { 0xf1 } else { 0xf0 }],
        0x01,
    )
}

#[derive(Clone, Copy)]
enum Operation {
    Bswap,
    Load,
    Store,
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    bytes: &'static [u8],
    width: usize,
    operation: Operation,
}

const CASES: [Case; 4] = [
    Case {
        name: "bswap",
        bytes: &[0x48, 0x0f, 0xcb],
        width: 8,
        operation: Operation::Bswap,
    },
    Case {
        name: "load",
        bytes: &[0x48, 0x0f, 0x38, 0xf0, 0x01],
        width: 8,
        operation: Operation::Load,
    },
    Case {
        name: "store",
        bytes: &[0x48, 0x0f, 0x38, 0xf1, 0x01],
        width: 8,
        operation: Operation::Store,
    },
    Case {
        name: "store-half",
        bytes: &[0x66, 0x0f, 0x38, 0xf1, 0x01],
        width: 2,
        operation: Operation::Store,
    },
];

fn prepare(fixture: &mut Fixture, case: Case) -> BoundarySnapshot {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = SLOT as u64;
    before.gpr[3] = DATA;
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if matches!(case.operation, Operation::Load) {
        memory[SLOT..SLOT + case.width].copy_from_slice(&reversed(DATA, case.width));
        before.gpr[0] = 0;
    }
    fixture.write_bytes(0, &memory);
    let mut after = before.clone();
    match case.operation {
        Operation::Bswap => {
            write_width(&mut after, 3, reversed_value(DATA, case.width), case.width)
        }
        Operation::Load => write_width(&mut after, 0, DATA, case.width),
        Operation::Store => {}
    }
    after.materialize_flags().unwrap();
    after = finish(after, PC, case.bytes.len());
    let mut after_memory = memory.clone();
    if matches!(case.operation, Operation::Store) {
        after_memory[SLOT..SLOT + case.width].copy_from_slice(&reversed(DATA, case.width));
    }
    before.materialize_flags().unwrap();
    BoundarySnapshot::memory(before, after, memory, after_memory)
}

#[test]
fn bswap_reverses_register_bytes_and_preserves_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for (prefix, width) in [(&[][..], 4), (&[0x48][..], 8)] {
        let mut bytes = prefix.to_vec();
        bytes.extend([0x0f, 0xcb]);
        let code = fixture.code(PC, &bytes);
        for &value in VALUES {
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = value;
            before.flags = 0xed7;
            let mut after = before.clone();
            write_width(&mut after, 3, reversed_value(value, width), width);
            after = finish(after, PC, bytes.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "width={width} value={value:#x}"
            );
            assert_eq!(state, after, "width={width} value={value:#x}");
        }
    }
}

#[test]
fn movbe_loads_and_stores_actual_reversed_memory_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        for store in [false, true] {
            let bytes = movbe(width, store);
            let code = fixture.code(PC, &bytes);
            for &value in VALUES {
                fixture.write_bytes(SLOT, &reversed(value, width));
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[1] = SLOT as u64;
                before.flags = 0xed7;
                let mut after = before.clone();
                if !store {
                    write_width(&mut after, 0, value, width);
                }
                after = finish(after, PC, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "store={store} width={width} value={value:#x}"
                );
                assert_eq!(state, after);
                let expected = if store {
                    reversed(DATA, width)
                } else {
                    reversed(value, width)
                };
                assert_eq!(&fixture.bytes()[SLOT..SLOT + width], expected);
            }
        }
    }
}

#[test]
fn every_reachable_byteswap_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::exact(case.name),
            |fixture| prepare(fixture, case),
        );
    }
    eprintln!("x64 byteswap BRK captured={captured}");
}

mod faults {
    use super::*;

    #[test]
    fn movbe_load_faults_preserve_destination_and_allow_retry() {
        let mut fixture = Fixture::new(CAPACITY);
        for width in [2, 4, 8] {
            let bytes = movbe(width, false);
            let code = fixture.code(PC, &bytes);
            for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::load(SLOT, width, page, "movbe-load"),
                    |fixture| {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = 0;
                        before.gpr[1] = SLOT as u64;
                        before.flags = 0xed7;
                        let mut memory = fixture.bytes();
                        memory[SLOT..SLOT + width].copy_from_slice(&reversed(DATA, width));
                        fixture.write_bytes(0, &memory);
                        (before, memory)
                    },
                    |fixture, before| {
                        let mut memory = fixture.bytes();
                        memory[SLOT..SLOT + width].copy_from_slice(&reversed(DATA, width));
                        fixture.write_bytes(0, &memory);
                        let mut after = before.clone();
                        write_width(&mut after, 0, DATA, width);
                        (finish(after, PC, bytes.len()), memory)
                    },
                );
            }
        }
    }

    #[test]
    fn exclusive_movbe_store_faults_preserve_old_memory_and_allow_retry() {
        store_matrix(false);
    }

    #[test]
    #[ignore = "Android LSE: ./gradlew device --args='shim -- x64_byteswap::faults::lse --ignored'"]
    fn lse_movbe_store_faults_preserve_old_memory_and_allow_retry() {
        assert!(Arena::host_features().lse(), "LSE device required");
        store_matrix(true);
    }

    fn store_matrix(lse: bool) {
        let mut fixture = Fixture::new(CAPACITY);
        let mut count = 0;
        for width in [2, 4, 8] {
            let bytes = movbe(width, true);
            let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
            for (slot, protected) in write_positions(width) {
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::write(slot, protected, width, "movbe-store"),
                    |fixture| {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = DATA;
                        before.gpr[1] = slot as u64;
                        before.flags = 0xed7;
                        let memory = fixture.bytes();
                        (before, memory)
                    },
                    |fixture, before| {
                        let mut memory = fixture.bytes();
                        memory[slot..slot + width].copy_from_slice(&reversed(DATA, width));
                        (finish(before.clone(), PC, bytes.len()), memory)
                    },
                );
                count += 1;
            }
        }
        eprintln!("x64 MOVBE store lse={lse}: {count} exact faults and retries");
    }
}
