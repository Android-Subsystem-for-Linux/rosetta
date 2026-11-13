use super::*;
use model::Model;

fn expected(before: &Frame, model: &Model, length: usize, exit: u64) -> Frame {
    let mut expected = before.clone();
    expected.gpr[0] = model.rax;
    expected.gpr[1] = model.rcx;
    expected.gpr[6] = model.rsi;
    expected.gpr[7] = model.rdi;
    expected = finish(expected, length);
    expected.exit = exit;
    expected
}

#[test]
fn every_reachable_string_word_restores_old_or_new_state() {
    for kind in [StringKind::Move, StringKind::Store, StringKind::Load] {
        for width in [1, 2, 4, 8] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = encoding(kind, width, false, false);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                if index != 0 && index % 16 == 0 {
                    drop(fixture);
                    fixture = Fixture::new(CAPACITY);
                }
                let (mut before, model) =
                    values::initial_for_test(&fixture, false, false, false, 1);
                before.deferred = [
                    0,
                    1,
                    u64::from(u32::MAX),
                    crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
                ];
                let mut old = before.clone();
                old.materialize_flags().unwrap();
                let final_model = model::run(kind, width, false, false, false, None, model.clone());
                let mut after = before.clone();
                after.flags = old.flags;
                after.deferred = [0; 4];
                after = expected(&after, &final_model, bytes.len(), before.exit);
                let original = model.memory.clone();
                fixture.write_bytes(0, &original);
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
                        let expected = if committed {
                            after.clone()
                        } else {
                            let mut expected = before.clone();
                            expected.exit = state.exit;
                            expected
                        };
                        assert_eq!(
                            architectural(state.clone()),
                            architectural(expected.clone()),
                            "{kind:?} width={width} offset={offset}"
                        );
                        assert_eq!(
                            &fixture.bytes(),
                            if committed {
                                &final_model.memory
                            } else {
                                &original
                            }
                        );
                    }
                    Stop::Boundary(ExitKind::Fallthrough) => {}
                    other => panic!("{kind:?} width={width} offset={offset}: {other:?}"),
                }
            }
        }
    }
}
