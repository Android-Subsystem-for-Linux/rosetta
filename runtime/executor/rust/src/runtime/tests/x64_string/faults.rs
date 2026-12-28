use super::*;
use model::Model;

fn expected_frame(before: &Frame, model: &Model, pc: u64, exit: u64) -> Frame {
    let mut expected = before.clone();
    expected.gpr[0] = model.rax;
    expected.gpr[1] = model.rcx;
    expected.gpr[6] = model.rsi;
    expected.gpr[7] = model.rdi;
    expected.pc = pc;
    expected.exit = exit;
    expected
}

struct RepFault<'a> {
    before: &'a Frame,
    initial: &'a Model,
    completed: &'a Model,
    final_model: &'a Model,
    case: FaultCase<'a>,
    length: usize,
}

fn check_rep_fault_and_retry(fixture: &mut Fixture, code: &Executable, rep: &RepFault<'_>) {
    let label = rep.case.label;
    let (_, _, mut state, _) = fixture.run_guarded_fault(code, rep.case, |fixture| {
        fixture.write_bytes(0, &rep.initial.memory);
        (rep.before.clone(), rep.initial.memory.clone())
    });
    assert_eq!(
        state,
        expected_frame(rep.before, rep.completed, PC, state.exit),
        "{label}"
    );
    assert_eq!(fixture.bytes(), rep.completed.memory, "{label}");
    fixture.write_bytes(0, &rep.completed.memory);
    let expected = expected_frame(
        rep.before,
        rep.final_model,
        PC + rep.length as u64,
        state.exit,
    );
    assert_eq!(
        fixture.execute(code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough),
        "{label}"
    );
    assert_eq!(state, expected, "{label}");
    assert_eq!(fixture.bytes(), rep.final_model.memory, "{label}");
}

#[test]
fn rep_second_iteration_faults_keep_exact_prefix_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [StringKind::Move, StringKind::Store, StringKind::Load] {
        for width in [1, 2, 4, 8] {
            for source_fault in [false, true] {
                if kind != StringKind::Move && source_fault != (kind == StringKind::Load) {
                    continue;
                }
                let bytes = encoding(kind, width, true, false);
                let code = fixture.code(PC, &bytes);
                let (mut before, mut model) =
                    values::initial_for_test(&fixture, true, false, false, 3);
                let is_source = source_fault || kind == StringKind::Load;
                if is_source {
                    before.gpr[6] = 0xc000 - width as u64;
                    model.rsi = before.gpr[6];
                } else {
                    before.gpr[7] = 0x1_0000 - width as u64;
                    model.rdi = before.gpr[7];
                }
                let completed = model::run(kind, width, true, false, false, Some(1), model.clone());
                let final_model = model::run(kind, width, true, false, false, None, model.clone());
                let fault_address = if is_source {
                    completed.rsi
                } else {
                    completed.rdi
                };
                let page_size = fixture.memory.page_size();
                let case = if is_source {
                    FaultCase::load(
                        fault_address as usize,
                        width,
                        FaultPage::NoAccess,
                        "string-rep",
                    )
                } else {
                    FaultCase::write(
                        fault_address as usize,
                        (fault_address as usize) & !(page_size - 1),
                        width,
                        "string-rep",
                    )
                };
                check_rep_fault_and_retry(
                    &mut fixture,
                    &code,
                    &RepFault {
                        before: &before,
                        initial: &model,
                        completed: &completed,
                        final_model: &final_model,
                        case,
                        length: bytes.len(),
                    },
                );
            }
        }
    }
}

#[test]
fn rep_stosb_wide_store_page_fault_keeps_exact_prefix_and_retries() {
    let bytes = encoding(StringKind::Store, 1, true, false);
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &bytes);
    let (mut before, mut model) = values::initial_for_test(&fixture, true, false, false, 64);
    let boundary = 0x1_0000_u64;
    let start = boundary - 0x1b;
    before.gpr[7] = start;
    model.rdi = start;
    let prefix = (boundary - start) as usize;
    let completed = model::run(
        StringKind::Store,
        1,
        true,
        false,
        false,
        Some(prefix),
        model.clone(),
    );
    let final_model = model::run(
        StringKind::Store,
        1,
        true,
        false,
        false,
        None,
        model.clone(),
    );
    let slot = completed.rdi as usize;
    let page_size = fixture.memory.page_size();
    check_rep_fault_and_retry(
        &mut fixture,
        &code,
        &RepFault {
            before: &before,
            initial: &model,
            completed: &completed,
            final_model: &final_model,
            case: FaultCase::write(slot, slot & !(page_size - 1), 1, "string-rep-wide"),
            length: bytes.len(),
        },
    );
}
