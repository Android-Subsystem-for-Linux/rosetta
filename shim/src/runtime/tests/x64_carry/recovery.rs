use super::*;

#[test]
fn every_reachable_carry_word_restores_old_or_new_deferred_state() {
    let mut captured = 0;
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for memory in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = immediate_encoding(kind, 4, memory, 1);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                if index != 0 && index % 16 == 0 {
                    drop(fixture);
                    fixture = Fixture::new(CAPACITY);
                }
                let mut before = fixture.state(PC, STACK);
                before.gpr[3] = if memory { 0x6000 } else { DATA };
                before.flags = 0xed7;
                before.deferred = [
                    0,
                    1,
                    u64::from(u32::MAX),
                    crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
                ];
                let mut old = before.clone();
                old.materialize_flags().unwrap();
                let (result, flags) = carry(kind, 4, DATA, 1, old.flags);
                let mut after = before.clone();
                if memory {
                    fixture.write_bytes(0x6000, &DATA.to_le_bytes()[..4]);
                } else {
                    after.gpr[3] = result;
                }
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, bytes.len());
                let original_memory = fixture.bytes();
                let mut committed_memory = original_memory.clone();
                if memory {
                    committed_memory[0x6000..0x6004].copy_from_slice(&result.to_le_bytes()[..4]);
                }
                let code = fixture.publish(artifact.with_trap(offset));
                let mut state = before.clone();
                match fixture.execute(&code, &mut state) {
                    Stop::Fault(fault) => {
                        assert_eq!(
                            fault.signal(),
                            libc::SIGTRAP,
                            "{kind:?} memory={memory} offset={offset}"
                        );
                        let committed = state.pc == after.pc;
                        assert_eq!(
                            architectural(state.clone()),
                            architectural((if committed { &after } else { &before }).clone()),
                            "{kind:?} memory={memory} offset={offset}"
                        );
                        assert_eq!(
                            &fixture.bytes(),
                            if committed {
                                &committed_memory
                            } else {
                                &original_memory
                            }
                        );
                        captured += 1;
                    }
                    Stop::Boundary(ExitKind::Fallthrough) => {}
                    other => panic!("{kind:?} memory={memory} offset={offset}: {other:?}"),
                }
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 ADC/SBB BRK captured={captured}");
}
