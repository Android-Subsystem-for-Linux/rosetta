use super::*;

#[test]
fn setcc_covers_all_conditions_and_preserves_register_high_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for code in 0..16 {
        for &flags in model::FLAGS {
            for form in 0..3 {
                let bytes = [0x0f, 0x90 | code, [0xc0, 0xc4, 0x00][form]];
                let executable = fixture.code(PC, &bytes);
                let mut before = fixture.state(PC, STACK);
                before.flags = flags;
                before.gpr[0] = DATA;
                let mut expected = before.clone();
                let value = u64::from(condition(flags, code));
                match form {
                    0 => write_width(&mut expected, 0, value, 1),
                    1 => {
                        let mut raw = expected.gpr[0].to_le_bytes();
                        raw[1] = value as u8;
                        expected.gpr[0] = u64::from_le_bytes(raw);
                    }
                    _ => {
                        before.gpr[0] = 0x4000;
                        expected.gpr[0] = 0x4000;
                    }
                }
                let mut memory = fixture.bytes();
                if form == 2 {
                    memory[0x4000] = value as u8;
                }
                fixture.write_bytes(0, &memory);
                expected = finish(expected, 3);
                let mut state = before;
                assert_eq!(
                    fixture.execute(&executable, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, expected, "setcc={code} flags={flags:#x} form={form}");
                assert_eq!(fixture.bytes(), memory);
                count += 1;
            }
        }
    }
    eprintln!("SETcc materialized conditions: {count} full Frame/memory cases");
}

#[test]
fn cmovcc_respects_width_and_skips_false_memory_reads() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for code in 0..16 {
        for &flags in model::FLAGS {
            for form in 0..4 {
                let prefix: &[u8] = match form {
                    0 | 1 => &[],
                    2 => &[0x66],
                    _ => &[0x48],
                };
                let mut bytes = prefix.to_vec();
                bytes.extend([0x0f, 0x40 | code, if form == 3 { 0x02 } else { 0xc2 }]);
                let width = if form == 2 {
                    2
                } else if form < 2 {
                    4
                } else {
                    8
                };
                let executable = fixture.code(PC, &bytes);
                let mut before = fixture.state(PC, STACK);
                before.flags = flags;
                before.gpr[0] = DATA;
                before.gpr[2] = if form == 3 { 0x4000 } else { SOURCE };
                let mut memory = fixture.bytes();
                memory[0x4000..0x4008].copy_from_slice(&SOURCE.to_le_bytes());
                fixture.write_bytes(0, &memory);
                let mut expected = before.clone();
                if condition(flags, code) {
                    if width == 4 {
                        expected.gpr[0] = (SOURCE as u32) as u64;
                    } else {
                        write_width(&mut expected, 0, SOURCE, width);
                    }
                }
                expected = finish(expected, bytes.len());
                let guard = (form == 3 && !condition(flags, code))
                    .then(|| Guard::new(&mut fixture.memory, 0x4000, FaultPage::NoAccess));
                if let Some(guard) = &guard {
                    guard.arm(&mut fixture.memory);
                }
                let mut state = before;
                assert_eq!(
                    fixture.execute(&executable, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "cmov={code} flags={flags:#x} form={form}"
                );
                if let Some(guard) = &guard {
                    guard.restore(&mut fixture.memory, &mut memory);
                }
                assert_eq!(state, expected, "cmov={code} flags={flags:#x} form={form}");
                assert_eq!(fixture.bytes(), memory);
                count += 1;
            }
        }
    }
    eprintln!("CMOVcc materialized conditions: {count} full Frame/memory cases");
}

#[test]
fn conditions_use_and_preserve_the_preceding_deferred_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for (left, right) in [(0xff, 1), (0x7f, 1), (0x80, 0x80)] {
        for code in 0..16 {
            let bytes = vec![0x00, 0xd8, 0x0f, 0x90 | code, 0xc2, 0x0f, 0x40 | code, 0xdc];
            let full = fixture.code(PC, &bytes);
            let prefix = fixture.code(PC, &[0x00, 0xd8]);
            let mut initial = fixture.state(PC, STACK);
            initial.gpr[0] = left;
            initial.gpr[3] = right;
            initial.gpr[2] = DATA;
            initial.gpr[4] = SOURCE;
            initial.flags = 0x202;
            let mut intermediate = initial.clone();
            assert_eq!(
                fixture.execute(&prefix, &mut intermediate),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            let mut expected = intermediate.clone();
            write_width(
                &mut expected,
                2,
                u64::from(condition(model::add_byte_flags(left, right), code)),
                1,
            );
            if condition(model::add_byte_flags(left, right), code) {
                expected.gpr[3] = (SOURCE as u32) as u64;
            }
            expected = finish(expected, bytes.len());
            let mut state = initial;
            assert_eq!(
                fixture.execute(&full, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(
                state, expected,
                "deferred condition={code} add={left:#x}+{right:#x}"
            );
        }
    }
}
