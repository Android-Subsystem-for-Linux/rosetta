use super::*;
use model::Model;

fn expected(before: &Frame, model: &Model, length: usize, exit: u64) -> Frame {
    let mut after = before.clone();
    after.gpr[0] = model.rax;
    after.gpr[1] = model.rcx;
    after.gpr[6] = model.rsi;
    after.gpr[7] = model.rdi;
    after.flags = model.flags;
    after.deferred = [0; 4];
    after = finish(after, length);
    after.exit = exit;
    after
}

#[test]
fn every_reachable_compare_string_word_restores_old_or_new_state() {
    for kind in [CompareStringKind::Compare, CompareStringKind::Scan] {
        for width in [1, 2, 4, 8] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = encoding(kind, width, None, false);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                if index != 0 && index % 16 == 0 {
                    drop(fixture);
                    fixture = Fixture::new(CAPACITY);
                }
                let (mut before, mut model) =
                    values::initial_for_test(&fixture, kind, width, None, false, false, 1);
                before.deferred = [
                    0,
                    1,
                    u64::from(u32::MAX),
                    crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
                ];
                let mut old = before.clone();
                old.materialize_flags().unwrap();
                model.flags = old.flags;
                let final_model = model::run(kind, width, None, false, false, None, model.clone());
                let after = expected(&before, &final_model, bytes.len(), before.exit);
                fixture.write_bytes(0, &model.memory);
                let code = fixture.publish(artifact.with_trap(offset));
                let mut state = before.clone();
                match fixture.execute(&code, &mut state) {
                    Stop::Fault(fault) => {
                        assert_eq!(
                            fault.signal(),
                            libc::SIGTRAP,
                            "{kind:?} width={width} offset={offset}"
                        );
                        let committed = state.pc == after.pc;
                        let mut expected = if committed {
                            after.clone()
                        } else {
                            before.clone()
                        };
                        expected.exit = state.exit;
                        assert_eq!(
                            architectural(state.clone()),
                            architectural(expected.clone()),
                            "{kind:?} width={width} offset={offset}"
                        );
                        assert_eq!(fixture.bytes(), model.memory);
                    }
                    Stop::Boundary(ExitKind::Fallthrough) => {}
                    other => panic!("{kind:?} width={width} offset={offset}: {other:?}"),
                }
            }
        }
    }
}
