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
fn cmovcc_covers_all_conditions_widths_and_source_forms() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for code in 0..16 {
        for &flags in model::FLAGS {
            for width in [2, 4, 8] {
                for memory_source in [false, true] {
                    let mut bytes = match width {
                        2 => vec![0x66],
                        4 => vec![],
                        _ => vec![0x48],
                    };
                    bytes.extend([0x0f, 0x40 | code, if memory_source { 0x02 } else { 0xc2 }]);
                    let executable = fixture.code(PC, &bytes);
                    let mut before = fixture.state(PC, STACK);
                    before.flags = flags;
                    before.gpr[0] = DATA;
                    before.gpr[2] = if memory_source { 0x4000 } else { SOURCE };
                    fixture.write(0x4000, SOURCE);
                    let memory = fixture.bytes();
                    let mut expected = before.clone();
                    let value = if condition(flags, code) { SOURCE } else { DATA };
                    if width == 4 {
                        expected.gpr[0] = u64::from(value as u32);
                    } else {
                        write_width(&mut expected, 0, value, width);
                    }
                    expected = finish(expected, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&executable, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "cmov={code} flags={flags:#x} width={width} memory={memory_source}"
                    );
                    assert_eq!(
                        state, expected,
                        "cmov={code} flags={flags:#x} width={width} memory={memory_source}"
                    );
                    assert_eq!(fixture.bytes(), memory);
                    count += 1;
                }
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

#[test]
fn cmov_uses_the_known_native_predicate_for_each_integer_flag_source() {
    let mut fixture = Fixture::new(CAPACITY);
    // name、AL 操作码、左右值、结果、架构算术 flags；逻辑运算未定义的 AF 取零。
    let cases = [
        ("add-carry-zero", 0x00, 0xff, 1, 0, 0x55),
        ("add-overflow", 0x00, 0x7f, 1, 0x80, 0x890),
        ("sub-borrow", 0x28, 0, 1, 0xff, 0x95),
        ("sub-zero", 0x28, 1, 1, 0, 0x44),
        ("sub-overflow", 0x28, 0x80, 1, 0x7f, 0x810),
        ("and-sign", 0x20, 0x80, 0xff, 0x80, 0x80),
        ("or-zero", 0x08, 0, 0, 0, 0x44),
        ("xor-parity-sign", 0x30, 0x55, 0xff, 0xaa, 0x84),
    ];
    for (name, opcode, left, right, result, flags) in cases {
        for cc in 0..16 {
            for width in [2, 4, 8] {
                for memory in [false, true] {
                    let mut bytes = vec![opcode, 0xd8];
                    if width == 2 {
                        bytes.push(0x66);
                    }
                    if width == 8 {
                        bytes.push(0x48);
                    }
                    bytes.extend([0x0f, 0x40 | cc, if memory { 0x11 } else { 0xd1 }]);
                    bytes.extend([0x41, 0x0f, 0x90 | cc, 0xc0]); // SETcc R8B
                    let code = fixture.code(PC, &bytes);
                    let mut initial = fixture.state(PC, STACK);
                    initial.gpr[0] = (DATA & !255) | left;
                    initial.gpr[1] = if memory { 0x4000 } else { SOURCE };
                    initial.gpr[2] = DATA;
                    initial.gpr[3] = right;
                    initial.flags = 0x202;
                    fixture.write(0x4000, SOURCE);
                    let mut expected = initial.clone();
                    expected.gpr[0] = (DATA & !255) | result;
                    expected.flags = 0x202 | flags;
                    let value = if condition(flags, cc) { SOURCE } else { DATA };
                    if width == 4 {
                        expected.gpr[2] = u64::from(value as u32);
                    } else {
                        write_width(&mut expected, 2, value, width);
                    }
                    write_width(&mut expected, 8, u64::from(condition(flags, cc)), 1);
                    expected = finish(expected, bytes.len());
                    assert_eq!(
                        fixture.execute(&code, &mut initial),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        initial, expected,
                        "{name} cc={cc} width={width} memory={memory}"
                    );
                    assert_eq!(fixture.read(0x4000), SOURCE);
                }
            }
        }
    }
}

#[test]
fn cmov_keeps_old_address_and_register_values_when_operands_overlap() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        for flags in [0, 0x40] {
            for memory in [false, true] {
                let mut bytes = match width {
                    2 => vec![0x66],
                    4 => vec![],
                    _ => vec![0x48],
                };
                bytes.extend([0x0f, 0x44, if memory { 0x00 } else { 0xc0 }]);
                let code = fixture.code(PC, &bytes);
                let mut initial = fixture.state(PC, STACK);
                initial.flags = flags;
                initial.gpr[0] = if memory { 0x4000 } else { DATA };
                fixture.write(0x4000, SOURCE);
                let mut expected = initial.clone();
                let value = if memory && flags != 0 {
                    SOURCE
                } else {
                    initial.gpr[0]
                };
                if width == 4 {
                    expected.gpr[0] = u64::from(value as u32);
                } else {
                    write_width(&mut expected, 0, value, width);
                }
                expected = finish(expected, bytes.len());
                assert_eq!(
                    fixture.execute(&code, &mut initial),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(
                    initial, expected,
                    "width={width} flags={flags:#x} memory={memory}"
                );
                assert_eq!(fixture.read(0x4000), SOURCE);
            }
        }
    }
}

#[test]
fn setcc_after_known_flags_writes_high_bytes_and_memory() {
    let mut fixture = Fixture::new(CAPACITY);
    // 整数前驱是 AL op BL，FP 前驱是 UCOMISD XMM0,XMM1；flags 为执行后的架构值。
    let integer = [
        (0x00, 0xff, 1, 0, 0x55),
        (0x28, 0, 1, 0xff, 0x95),
        (0x28, 1, 1, 0, 0x44),
        (0x28, 0x80, 1, 0x7f, 0x810),
        (0x20, 0x80, 0xff, 0x80, 0x80),
    ];
    let fp = [
        (1.0f64, 2.0f64, 0x01),
        (2.0, 2.0, 0x40),
        (3.0, 2.0, 0),
        (f64::NAN, 2.0, 0x45),
    ];
    let mut cases = vec![];
    for (opcode, left, right, result, flags) in integer {
        cases.push((vec![opcode, 0xd8], left, right, result, [0.0, 0.0], flags));
    }
    for (left, right, flags) in fp {
        cases.push((vec![0x66, 0x0f, 0x2e, 0xc1], 0, 0, 0, [left, right], flags));
    }
    for (prefix, left, right, result, vectors, flags) in cases {
        for cc in 0..16 {
            for memory in [false, true] {
                let mut bytes = prefix.clone();
                // SETcc [RCX] 或 SETcc DH（无 REX 的 modrm 6）。
                bytes.extend([0x0f, 0x90 | cc, if memory { 0x01 } else { 0xc6 }]);
                let code = fixture.code(PC, &bytes);
                let mut initial = fixture.state(PC, STACK);
                initial.gpr[0] = (DATA & !255) | left;
                initial.gpr[1] = 0x4000;
                initial.gpr[2] = DATA;
                initial.gpr[3] = right;
                initial.flags = 0x202;
                for (lane, value) in vectors.into_iter().enumerate() {
                    initial.q[lane][..8].copy_from_slice(&value.to_bits().to_le_bytes());
                }
                fixture.write(0x4000, SOURCE);
                let mut expected = initial.clone();
                expected.gpr[0] = (DATA & !255) | result;
                expected.flags = 0x202 | flags;
                let value = u64::from(condition(flags, cc));
                let mut stored = SOURCE;
                if memory {
                    stored = (SOURCE & !255) | value;
                } else {
                    expected.gpr[2] = (DATA & !0xff00) | value << 8;
                }
                expected = finish(expected, bytes.len());
                assert_eq!(
                    fixture.execute(&code, &mut initial),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(
                    initial, expected,
                    "prefix={prefix:02x?} cc={cc} memory={memory}"
                );
                assert_eq!(fixture.read(0x4000), stored);
            }
        }
    }
}
