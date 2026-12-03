use super::*;
use model::{cmpxchg, xadd};

const OLD: u64 = 0x8000_0000_dead_beef;
const SOURCE: u64 = 0x1234_5678_9abc_def0;

#[test]
fn every_reachable_atomic_word_restores_exactly_one_commit() {
    let mut captured = 0;
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for memory in [false, true] {
                for delta in [0, 1] {
                    if xadd_op && delta != 0 {
                        continue;
                    }
                    let bytes = encoding(xadd_op, 4, memory, memory);
                    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let mut fixture = Fixture::new(CAPACITY);
                    for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                        if index != 0 && index % 16 == 0 {
                            drop(fixture);
                            fixture = Fixture::new(CAPACITY);
                        }
                        let expected = OLD.wrapping_add(delta);
                        let matches = expected as u32 == OLD as u32;
                        fixture.write(SLOT, OLD);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = if xadd_op { DATA } else { expected };
                        before.gpr[2] = SOURCE;
                        before.gpr[3] = if memory { SLOT } else { OLD };
                        before.flags = 0xed7;
                        before.deferred = [
                            0,
                            1,
                            u64::from(u32::MAX),
                            crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
                        ];
                        let mut old = before.clone();
                        old.materialize_flags().unwrap();
                        let (result, flags) = if xadd_op {
                            let (result, flags, _) = xadd(OLD, SOURCE, 4, old.flags);
                            (result, flags)
                        } else {
                            cmpxchg(expected, OLD, SOURCE, 4, old.flags)
                        };
                        let mut after = before.clone();
                        if xadd_op {
                            write_width(&mut after, 2, OLD, 4);
                        } else if !matches {
                            write_width(&mut after, 0, OLD, 4);
                        }
                        if !memory && (xadd_op || matches) {
                            write_width(&mut after, 3, result, 4);
                        }
                        after.flags = flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let original_memory = fixture.bytes();
                        let mut committed_memory = original_memory.clone();
                        if memory && (xadd_op || matches) {
                            committed_memory[SLOT as usize..SLOT as usize + 4]
                                .copy_from_slice(&result.to_le_bytes()[..4]);
                        }
                        let code = fixture.publish(artifact.with_trap(offset));
                        let mut state = before.clone();
                        match fixture.execute(&code, &mut state) {
                            Stop::Fault(fault) => {
                                assert_eq!(
                                    fault.signal(),
                                    libc::SIGTRAP,
                                    "lse={lse} xadd={xadd_op} memory={memory} delta={delta} offset={offset}"
                                );
                                let committed = state.pc == after.pc;
                                assert_eq!(
                                    architectural(state.clone()),
                                    architectural(
                                        (if committed { &after } else { &before }).clone()
                                    ),
                                    "lse={lse} xadd={xadd_op} memory={memory} delta={delta} offset={offset} committed={committed}"
                                );
                                assert_eq!(
                                    &fixture.bytes(),
                                    if committed {
                                        &committed_memory
                                    } else {
                                        &original_memory
                                    },
                                    "lse={lse} xadd={xadd_op} memory={memory} delta={delta} offset={offset} committed={committed}"
                                );
                                captured += 1;
                            }
                            Stop::Boundary(ExitKind::Fallthrough) => {}
                            other => panic!(
                                "lse={lse} xadd={xadd_op} memory={memory} delta={delta} offset={offset}: {other:?}"
                            ),
                        }
                    }
                }
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 XADD/CMPXCHG BRK captured={captured}");
}
