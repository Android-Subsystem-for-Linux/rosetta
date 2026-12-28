use super::*;
use crate::runtime::tests::x64_fixture::{
    guard::{FaultCase, FaultPage, Guard},
    write_slot,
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
                    let page_size = rustix::param::page_size() as u64;
                    let base = SLOT.next_multiple_of(page_size);
                    let next = base + page_size;
                    let mut positions = vec![(base, base), (base + 1, base)];
                    if bits != 8 {
                        let slot = next - u64::from(bits / 8) + 1;
                        positions.extend([(slot, base), (slot, next)]);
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
    if matches!(protection, FaultPage::ReadOnly) && !case.writes_memory() {
        let guard = Guard::new(&mut fixture.memory, page as usize, protection);
        fixture.write(slot, OLD);
        let before = case.input(fixture, slot, 0x1234_5678_9abc_def0);
        let mut memory = fixture.bytes();
        let (expected, _) = case.expected(&before, OLD, case.bytes().len());
        guard.arm(&mut fixture.memory);
        let mut state = before;
        let stop = fixture.execute(code, &mut state);
        guard.restore(&mut fixture.memory, &mut memory);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough), "{case:?}");
        assert_eq!(state, expected, "{case:?}");
        assert_eq!(fixture.bytes(), memory);
        return;
    }
    let width = usize::from(case.bits / 8);
    let label = format!("{case:?}");
    let fault_case = if matches!(protection, FaultPage::ReadOnly) {
        FaultCase::write(slot as usize, page as usize, width, &label)
    } else {
        FaultCase::load_at(slot as usize, page as usize, width, protection, &label)
    };
    let (_, before, mut state, mut memory) =
        fixture.run_guarded_fault(code, fault_case, |fixture| {
            fixture.write(slot, OLD);
            let before = case.input(fixture, slot, 0x1234_5678_9abc_def0);
            (before, fixture.bytes())
        });
    assert_eq!(
        materialized(&state),
        materialized(&before),
        "{case:?} {protection:?} slot={slot:#x}"
    );
    assert_eq!(fixture.bytes(), memory, "partial memory ALU write");
    let fresh = OLD ^ 0x55aa;
    write_slot(&mut memory, slot as usize, fresh, width);
    fixture.write_bytes(0, &memory);
    let (expected, result) = case.expected(&before, fresh, case.bytes().len());
    write_slot(&mut memory, slot as usize, result, width);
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
