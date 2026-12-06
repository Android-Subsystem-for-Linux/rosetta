use super::*;

#[test]
#[ignore = "requires real FEAT_LSE; execute explicitly on supported device"]
fn every_reachable_rmw_word_preserves_pre_or_post_atomic_state_without_reexecution() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    let (mut captured, mut unreached) = (0, 0);
    for kind in OPERATIONS {
        for (source, destination, base, pressure) in
            [(0, 0, 1, false), (16, 17, 28, false), (16, 17, 28, true)]
        {
            let case = Case {
                kind,
                size: 3,
                acquire: true,
                release: true,
                source,
                destination,
                base,
            };
            let words = if pressure {
                Fixture::pressure(case)
            } else {
                vec![case.word()]
            };
            let artifact = Fixture::artifact(&words);
            if pressure {
                Fixture::lanes(&artifact);
            }
            let pc = PC + (words.len() as u64 - 1) * 4;
            let committed_at = artifact
                .state_points()
                .iter()
                .find(|point| point.memory && point.pc == crate::recovery::Pc::Guest(pc))
                .unwrap()
                .end as usize;
            let mut before = case.input(INPUT);
            before.gpr[3] = OFFSET;
            for offset in (0..artifact.code().len()).step_by(4) {
                fixture.reset(INITIAL);
                let code = fixture.publish(artifact.with_trap(offset));
                let mut state = before.clone();
                match fixture.run(&code, &mut state) {
                    Stop::Fault(fault) => {
                        assert_eq!(fault.signal(), libc::SIGTRAP, "{case:?} offset={offset}");
                        let committed = offset >= committed_at;
                        let mut expected = if committed {
                            case.after(&before, INITIAL)
                        } else {
                            before.clone()
                        };
                        expected.pc = if committed {
                            pc + 4
                        } else if pressure {
                            let point = artifact
                                .state_points()
                                .iter()
                                .find(|point| {
                                    point.start as usize <= offset && offset < point.end as usize
                                })
                                .unwrap();
                            let crate::recovery::Pc::Guest(pc) = point.pc else {
                                panic!("prefix PC model");
                            };
                            pc
                        } else {
                            PC
                        };
                        expected.window_base = fixture.memory.base();
                        assert_eq!(state, expected, "{case:?} offset={offset}");
                        let mut memory = fixture.bytes(true).to_vec();
                        if committed {
                            memory[OFFSET as usize..OFFSET as usize + 8].copy_from_slice(
                                &case
                                    .update(INITIAL, Case::read(&before, source))
                                    .to_le_bytes(),
                            );
                        }
                        assert_eq!(fixture.bytes(false), memory, "{case:?} offset={offset}");
                        captured += 1;
                    }
                    Stop::Boundary(ExitKind::Fallthrough) => unreached += 1,
                    other => panic!("{case:?} offset={offset}: {other:?}"),
                }
            }
        }
    }
    eprintln!("RMW real BRK captured={captured}; unreached_not_passed={unreached}");
    assert!(captured > 100);
}
