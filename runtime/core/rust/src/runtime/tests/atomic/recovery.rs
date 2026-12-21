//! 每个可达发射词真实 BRK；已提交 CAS 只根据本次真实内存判断，不重放。
use super::*;

#[test]
#[ignore = "requires real HWCAP_ATOMICS; run the CAS device suite explicitly"]
fn each_reachable_emitted_word_recovers_original_or_committed_atomic_state() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    let mut captured = 0;
    let mut unreached = 0;
    for (expected, desired, base, pressure) in
        [(0, 1, 2, false), (16, 17, 28, false), (27, 18, 31, true)]
    {
        let case = Case {
            size: 3,
            acquire: true,
            release: true,
            expected,
            desired,
            base,
        };
        let words = if pressure {
            Fixture::pressure(case)
        } else {
            vec![case.word()]
        };
        let artifact = Fixture::artifact(&words);
        if pressure {
            Fixture::assert_lanes(&artifact);
        }
        let cas_pc = PC + (words.len() as u64 - 1) * 4;
        let committed_at = support::memory_commit_end(&artifact, cas_pc);
        let mut before = case.input();
        before.gpr[3] = OFFSET;
        let old = Case::read(&before, expected);
        for offset in (0..artifact.code().len()).step_by(4) {
            fixture.reset(old);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            let context = format!("{case:?} offset={offset}");
            if support::classify_brk(
                fixture.execute(&code, &mut state),
                ExitKind::Fallthrough,
                &context,
            )
            .is_some()
            {
                let committed = offset >= committed_at;
                let mut expected_state = if committed {
                    case.after(&before, old)
                } else {
                    before.clone()
                };
                expected_state.pc = if committed {
                    cas_pc + 4
                } else if pressure {
                    // Prefix consists of real LDXR/CLREX and identity ADDs.
                    // Their state is unchanged; PC coverage here is the declared point model.
                    support::guest_pc_at(&artifact, offset)
                } else {
                    PC
                };
                assert!(state.pc >= PC && state.pc <= cas_pc + 4);
                if !committed {
                    assert!(state.pc <= cas_pc);
                }
                expected_state.window_base = fixture.window.base();
                assert_eq!(state, expected_state, "{context}");
                let mut expected_memory = Fixture::bytes(&fixture.reference).to_vec();
                if committed {
                    expected_memory[OFFSET as usize..OFFSET as usize + 8]
                        .copy_from_slice(&Case::read(&before, desired).to_le_bytes());
                }
                assert_eq!(
                    Fixture::bytes(&fixture.window),
                    expected_memory,
                    "{context}"
                );
                captured += 1;
            } else {
                unreached += 1;
            }
        }
    }
    eprintln!("CAS actual BRK: captured={captured}; unreached_not_passed={unreached}");
    assert!(captured > 40);
}
