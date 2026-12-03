use super::*;

#[test]
fn every_reachable_condition_word_recovers_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for form in 0..4 {
        let bytes: &[u8] = match form {
            0 => &[0x0f, 0x94, 0xc0],
            1 => &[0x0f, 0x94, 0x01],
            2 => &[0x0f, 0x44, 0xc2],
            _ => &[0x0f, 0x44, 0x01],
        };
        let artifact = Fixture::artifact(PC, bytes, Fixture::x64_target(false));
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index != 0 && index % 16 == 0 {
                drop(fixture);
                fixture = Fixture::new(CAPACITY);
            }
            let mut before = fixture.state(PC, STACK);
            before.flags = 0x40;
            before.gpr[0] = DATA;
            before.gpr[1] = 0x4000;
            before.gpr[2] = SOURCE;
            let mut memory = fixture.bytes();
            memory[0x4000..0x4008].copy_from_slice(&SOURCE.to_le_bytes());
            if form == 1 {
                memory[0x4000] = 1;
            }
            fixture.write_bytes(0, &memory);
            let mut expected = before.clone();
            match form {
                0 => write_width(&mut expected, 0, 1, 1),
                2 | 3 => expected.gpr[0] = (SOURCE as u32) as u64,
                _ => {}
            }
            expected = finish(expected, bytes.len());
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "form={form} offset={offset}");
                    let committed = state.pc == expected.pc;
                    recovered(
                        &state,
                        if committed { &expected } else { &before },
                        &format!("form={form} offset={offset} committed={committed}"),
                    );
                    assert_eq!(fixture.bytes(), memory, "form={form} offset={offset}");
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("form={form} offset={offset}: {other:?}"),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 condition BRK captured={captured}");
}

#[test]
fn known_flag_setcc_words_recover_before_or_after_the_byte_write() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    // CMP EAX,EBX 之后的 SETE AL、SETE AH、SETE [RCX]；陷阱只落在 SETE 的字上时
    // 现场是 CMP 之后或 SETE 之后。
    for (form, tail) in [[0x0f, 0x94, 0xc0], [0x0f, 0x94, 0xc4], [0x0f, 0x94, 0x01]]
        .into_iter()
        .enumerate()
    {
        let bytes = [&[0x39, 0xd8][..], &tail].concat();
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index != 0 && index % 16 == 0 {
                drop(fixture);
                fixture = Fixture::new(CAPACITY);
            }
            let mut before = fixture.state(PC, STACK);
            before.flags = 0x202;
            before.gpr[0] = DATA;
            before.gpr[1] = 0x4000;
            before.gpr[3] = DATA;
            let mut memory = fixture.bytes();
            memory[0x4000..0x4008].copy_from_slice(&SOURCE.to_le_bytes());
            fixture.write_bytes(0, &memory);
            let mut compared = before.clone();
            compared.pc = PC + 2;
            compared.flags = 0x246;
            let mut expected = compared.clone();
            match form {
                0 => write_width(&mut expected, 0, 1, 1),
                1 => expected.gpr[0] = (DATA & !0xff00) | 0x100,
                _ => {}
            }
            expected = finish(expected, bytes.len());
            let mut committed_memory = memory.clone();
            if form == 2 {
                committed_memory[0x4000] = 1;
            }
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "form={form} offset={offset}");
                    let (reference, bytes) = match state.pc {
                        pc if pc == PC => (&before, &memory),
                        pc if pc == PC + 2 => (&compared, &memory),
                        _ => (&expected, &committed_memory),
                    };
                    recovered(
                        &state,
                        reference,
                        &format!("form={form} offset={offset} pc={:#x}", state.pc),
                    );
                    assert_eq!(&fixture.bytes(), bytes, "form={form} offset={offset}");
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("form={form} offset={offset}: {other:?}"),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 known-flag SETcc BRK captured={captured}");
}
