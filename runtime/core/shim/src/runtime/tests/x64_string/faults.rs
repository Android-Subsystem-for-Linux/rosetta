use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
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

#[test]
fn rep_second_iteration_faults_keep_exact_prefix_and_allow_retry() {
    for kind in [StringKind::Move, StringKind::Store, StringKind::Load] {
        for width in [1, 2, 4, 8] {
            for source_fault in [false, true] {
                if kind != StringKind::Move && source_fault != (kind == StringKind::Load) {
                    continue;
                }
                let bytes = encoding(kind, width, true, false);
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.code(PC, &bytes);
                let (mut before, mut model) =
                    values::initial_for_test(&fixture, true, false, false, 3);
                match (kind, source_fault) {
                    (StringKind::Move, true) => {
                        before.gpr[6] = SRC + 0x1000 - width as u64;
                        model.rsi = before.gpr[6];
                    }
                    (StringKind::Move, false) => {
                        before.gpr[7] = DST + 0x1000 - width as u64;
                        model.rdi = before.gpr[7];
                    }
                    (StringKind::Store, _) => {
                        before.gpr[7] = DST + 0x1000 - width as u64;
                        model.rdi = before.gpr[7];
                    }
                    (StringKind::Load, _) => {
                        before.gpr[6] = SRC + 0x1000 - width as u64;
                        model.rsi = before.gpr[6];
                    }
                }
                let completed = model::run(kind, width, true, false, false, Some(1), model.clone());
                let final_model = model::run(kind, width, true, false, false, None, model.clone());
                let fault_address = match (kind, source_fault) {
                    (StringKind::Move, true) => completed.rsi,
                    (StringKind::Move, false) => completed.rdi,
                    (StringKind::Store, _) => completed.rdi,
                    (StringKind::Load, _) => completed.rsi,
                };
                let page = if source_fault || kind == StringKind::Load {
                    FaultPage::NoAccess
                } else {
                    FaultPage::ReadOnly
                };
                let guard_offset = (fault_address as usize) & !0xfff;
                let guard = Guard::new(&mut fixture.memory, guard_offset, page);
                let mut memory = model.memory.clone();
                fixture.write_bytes(0, &memory);
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                let reference = if matches!(page, FaultPage::ReadOnly) {
                    guard.write_fault_reference(&fixture.memory, fault_address)
                } else {
                    // SAFETY: The protected mapping remains owned by the serial fixture.
                    unsafe {
                        native::reference(
                            Access::Load,
                            (fixture.memory.base() + fault_address) as *mut u8,
                            0,
                        )
                    }
                    .unwrap()
                };
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("{kind:?} width={width} source_fault={source_fault}: {stop:?}")
                };
                guard.check(
                    &fault,
                    &reference,
                    fault_address,
                    width,
                    "string-rep",
                    &maps,
                );
                let expected = expected_frame(&before, &completed, PC, state.exit);
                assert_eq!(
                    state, expected,
                    "{kind:?} width={width} source_fault={source_fault}"
                );
                assert_eq!(fixture.bytes(), completed.memory);
                fixture.write_bytes(0, &completed.memory);
                let expected =
                    expected_frame(&before, &final_model, PC + bytes.len() as u64, state.exit);
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, expected);
                assert_eq!(fixture.bytes(), final_model.memory);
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
    let start = DST + 0x0fe5;
    before.gpr[7] = start;
    model.rdi = start;
    let prefix = 0x1000 - 0x0fe5;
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
    let fault_address = completed.rdi;
    let guard_offset = (fault_address as usize) & !0xfff;
    let guard = Guard::new(&mut fixture.memory, guard_offset, FaultPage::ReadOnly);
    let mut memory = model.memory.clone();
    fixture.write_bytes(0, &memory);
    guard.arm(&mut fixture.memory);
    let maps = guard.mappings(&fixture.memory);
    let mut state = before.clone();
    let stop = fixture.execute(&code, &mut state);
    let reference = guard.write_fault_reference(&fixture.memory, fault_address);
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("wide rep stosb did not fault at read-only page: {stop:?}")
    };
    guard.check(
        &fault,
        &reference,
        fault_address,
        1,
        "string-rep-wide",
        &maps,
    );
    let expected = expected_frame(&before, &completed, PC, state.exit);
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), completed.memory);
    fixture.write_bytes(0, &completed.memory);
    let expected = expected_frame(&before, &final_model, PC + bytes.len() as u64, state.exit);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), final_model.memory);
}
