use super::*;

fn execute(bytes: &[u8], case: Case, slot: u64, configure: impl FnOnce(&mut Frame)) {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.publish(Fixture::artifact(PC, bytes, Fixture::x64_target(case.lse)));
    let old = 0x8000_0000_dead_beef;
    fixture.write(slot, old);
    let mut before = case.input(&fixture, slot, 0x1234_5678_9abc_def0);
    configure(&mut before);
    let (expected, result) = case.expected(&before, old, bytes.len());
    let mut memory = fixture.bytes();
    let width = usize::from(case.bits / 8);
    memory[slot as usize..slot as usize + width].copy_from_slice(&result.to_le_bytes()[..width]);
    let mut state = before;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough),
        "{bytes:02x?}"
    );
    assert_eq!(state, expected, "{bytes:02x?}");
    assert_eq!(fixture.bytes(), memory, "{bytes:02x?}");
}

#[test]
fn all_gpr_destinations_and_address_aliases_use_the_old_inputs() {
    for bits in [8, 16, 32, 64] {
        for op in OPERATIONS {
            for index in 0..16 {
                for form in [Form::MemoryLeft, Form::MemoryRight] {
                    let case = Case {
                        op,
                        bits,
                        form,
                        lane: Lane::low(index),
                        lse: false,
                    };
                    execute(&case.bytes(), case, SLOT + 1, |state| {
                        // RBX同时是寻址基址和操作数时，源值必须取该旧地址的相应位宽。
                        state.gpr[3] = SLOT + 1;
                    });
                }
            }
        }
    }
    let case = Case {
        op: Alu::Add,
        bits: 8,
        form: Form::MemoryRight,
        lane: Lane::high(0),
        lse: false,
    };
    execute(&[0x02, 0x20], case, SLOT + 1, |state| {
        state.gpr[0] = SLOT + 1;
    }); // ADD AH,[RAX].
    let case = Case {
        op: Alu::Sub,
        bits: 64,
        form: Form::MemoryRight,
        lane: Lane::low(2),
        lse: false,
    };
    execute(&[0x48, 0x2b, 0x54, 0x93, 0xf8], case, SLOT, |state| {
        state.gpr[2] = 3;
        state.gpr[3] = SLOT - 4;
    }); // SUB RDX,[RBX+RDX*4-8].
}

#[test]
fn rip_relative_fs_gs_and_address_size_keep_the_full_effective_address() {
    let slot = SLOT + 1;
    for (form, opcode) in [(Form::MemoryRight, 0x03), (Form::MemoryLeft, 0x01)] {
        let case = Case {
            op: Alu::Add,
            bits: 64,
            form,
            lane: Lane::low(2),
            lse: false,
        };
        let mut bytes = vec![0x48, opcode, 0x15];
        bytes.extend(((slot as i64 - (PC + 7) as i64) as i32).to_le_bytes());
        execute(&bytes, case, slot, |_| {});
        // [RBX] 与 [RBX+RSI*4-8]；段基址与 32 位截断各自独立。
        for (prefix, tls) in [(None, 0), (Some(0x64), 2), (Some(0x65), 3)] {
            for address32 in [false, true] {
                for indexed in [false, true] {
                    let mut bytes: Vec<u8> = prefix.into_iter().collect();
                    if address32 {
                        bytes.push(0x67);
                    }
                    bytes.extend([0x48, opcode]);
                    bytes.extend::<&[u8]>(if indexed {
                        &[0x54, 0xb3, 0xf8]
                    } else {
                        &[0x13]
                    });
                    let segment = if prefix.is_some() { 0x1000 } else { 0 };
                    execute(&bytes, case, slot, |state| {
                        state.gpr[3] = slot - segment;
                        state.gpr[6] = 2;
                        if address32 {
                            state.gpr[3] |= 0xdead_beef_0000_0000;
                            state.gpr[6] |= 0x5a5a_0000_0000_0000;
                        }
                        if prefix.is_some() {
                            state.tls[tls] = segment;
                        }
                    });
                }
            }
        }
    }
}
