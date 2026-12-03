use super::*;
use crate::runtime::tests::{
    context_faults::native::{self, Access},
    x64_fixture::guard::{FaultPage, Guard},
};

const OLD: u64 = 0x8000_0000_dead_beef;

#[test]
fn real_page_faults_keep_original_state_and_retry_reads_current_memory() {
    for lse in [false, true] {
        for bits in [8, 16, 32, 64] {
            for op in OPERATIONS {
                for form in [
                    Form::MemoryLeft,
                    Form::MemoryRight,
                    Form::Immediate {
                        value: 0,
                        short: false,
                    },
                ] {
                    let case = Case {
                        op,
                        bits,
                        form,
                        lane: Lane::low(2),
                        lse,
                    };
                    let mut positions = vec![(SLOT, SLOT), (SLOT + 1, SLOT)];
                    if bits != 8 {
                        let slot = 0x7000 - u64::from(bits / 8) + 1;
                        positions.extend([(slot, 0x6000), (slot, 0x7000)]);
                    }
                    let bytes = case.bytes();
                    let mut fixture = Fixture::new(CAPACITY);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for (slot, page_address) in positions {
                        for protection in [
                            FaultPage::NoAccess,
                            FaultPage::EndOfFile,
                            FaultPage::ReadOnly,
                        ] {
                            run(&mut fixture, &code, case, slot, page_address, protection);
                        }
                    }
                }
            }
        }
    }
}

fn run(
    fixture: &mut Fixture,
    code: &Executable,
    case: Case,
    slot: u64,
    page: u64,
    protection: FaultPage,
) {
    let guard = Guard::new(&mut fixture.memory, page as usize, protection);
    fixture.write(slot, OLD);
    let before = case.input(fixture, slot, 0x1234_5678_9abc_def0);
    let mut memory = fixture.bytes();
    guard.arm(&mut fixture.memory);
    let maps = guard.mappings(&fixture.memory);
    let mut state = before.clone();
    let stop = fixture.execute(code, &mut state);
    let read_only_success = matches!(protection, FaultPage::ReadOnly) && !case.writes_memory();
    if read_only_success {
        let (expected, _) = case.expected(&before, OLD, case.bytes().len());
        guard.restore(&mut fixture.memory, &mut memory);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough), "{case:?}");
        assert_eq!(state, expected, "{case:?}");
        assert_eq!(fixture.bytes(), memory);
        return;
    }
    let fault_address = slot.max(page);
    // SAFETY: 串行夹具保留该不可读/不可写映射，oracle只访问已确定的故障地址。
    let reference = unsafe {
        native::reference(
            if matches!(protection, FaultPage::ReadOnly) {
                Access::StoreByte
            } else {
                Access::Load
            },
            (fixture.memory.base() + fault_address) as *mut u8,
            0,
        )
    }
    .unwrap();
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("{case:?} {protection:?} slot={slot:#x}: {stop:?}")
    };
    guard.check(
        &fault,
        &reference,
        slot,
        usize::from(case.bits / 8),
        &format!("{case:?}"),
        &maps,
    );
    assert_eq!(
        materialized(&state),
        materialized(&before),
        "{case:?} {protection:?} slot={slot:#x}"
    );
    assert_eq!(fixture.bytes(), memory, "partial memory ALU write");
    let fresh = OLD ^ 0x55aa;
    let width = usize::from(case.bits / 8);
    memory[slot as usize..slot as usize + width].copy_from_slice(&fresh.to_le_bytes()[..width]);
    fixture.write_bytes(0, &memory);
    let (expected, result) = case.expected(&before, fresh, case.bytes().len());
    memory[slot as usize..slot as usize + width].copy_from_slice(&result.to_le_bytes()[..width]);
    assert_eq!(
        fixture.execute(code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(
        materialized(&state),
        materialized(&expected),
        "fresh retry {case:?}"
    );
    assert_eq!(fixture.bytes(), memory);
}

/// 延迟记录与物化后的 RFLAGS 是同一架构状态；恢复可以给出任一形式。
fn materialized(frame: &Frame) -> Frame {
    let mut frame = frame.clone();
    frame.materialize_flags().unwrap();
    frame
}
