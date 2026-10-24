use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use model::Model;

fn expected(before: &Frame, model: &Model, pc: u64, exit: u64) -> Frame {
    let mut after = before.clone();
    after.gpr[0] = model.rax;
    after.gpr[1] = model.rcx;
    after.gpr[6] = model.rsi;
    after.gpr[7] = model.rdi;
    after.flags = model.flags;
    after.deferred = [0; 4];
    after.pc = pc;
    after.exit = exit;
    after
}

#[test]
fn second_compare_faults_keep_previous_flags_and_allow_retry() {
    for kind in [CompareStringKind::Compare, CompareStringKind::Scan] {
        for width in [1, 2, 4, 8] {
            for source_fault in [false, true] {
                if kind == CompareStringKind::Scan && source_fault {
                    continue;
                }
                let repeat = Some(CompareRepeat::Equal);
                let bytes = encoding(kind, width, repeat, false);
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.code(PC, &bytes);
                let (mut before, mut model) =
                    values::initial_for_test(&fixture, kind, width, repeat, false, false, 3);
                if source_fault {
                    before.gpr[6] = SRC + 0x1000 - width as u64;
                    model.rsi = before.gpr[6];
                } else {
                    before.gpr[7] = DST + 0x1000 - width as u64;
                    model.rdi = before.gpr[7];
                }
                let sequence_base = if source_fault {
                    before.gpr[6]
                } else {
                    before.gpr[7]
                } as usize;
                for (index, value) in [1u64, 1, 0, 1].into_iter().enumerate() {
                    let address = sequence_base + index * width;
                    model.memory[address..address + width]
                        .copy_from_slice(&value.to_le_bytes()[..width]);
                }
                let completed =
                    model::run(kind, width, repeat, false, false, Some(1), model.clone());
                let final_model =
                    model::run(kind, width, repeat, false, false, None, model.clone());
                let fault_address = if source_fault {
                    completed.rsi
                } else {
                    completed.rdi
                };
                let guard = Guard::new(
                    &mut fixture.memory,
                    (fault_address as usize) & !0xfff,
                    FaultPage::NoAccess,
                );
                let mut memory = model.memory.clone();
                fixture.write_bytes(0, &memory);
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                // SAFETY: The protected mapping remains owned by the serial fixture.
                let reference = unsafe {
                    native::reference(
                        Access::Load,
                        (fixture.memory.base() + fault_address) as *mut u8,
                        0,
                    )
                }
                .unwrap();
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("{kind:?} width={width} source_fault={source_fault}: {stop:?}")
                };
                guard.check(
                    &fault,
                    &reference,
                    fault_address,
                    width,
                    "compare-string",
                    &maps,
                );
                let prefix = expected(&before, &completed, PC, state.exit);
                assert_eq!(state, prefix);
                assert_eq!(fixture.bytes(), completed.memory);
                fixture.write_bytes(0, &completed.memory);
                let expected = expected(&before, &final_model, PC + bytes.len() as u64, state.exit);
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
