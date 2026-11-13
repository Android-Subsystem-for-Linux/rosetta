use super::*;

fn mov(destination: Lane, source: Lane, reverse: bool) -> Vec<u8> {
    let (register, memory) = if reverse {
        (destination, source)
    } else {
        (source, destination)
    };
    let mut bytes = Lane::prefixes(8, register, memory);
    bytes.extend([
        if reverse { 0x8a } else { 0x88 },
        0xc0 | (register.encoded() << 3) | memory.encoded(),
    ]);
    bytes
}

#[test]
fn mov_byte_registers_cover_legacy_high_bytes_rex_low_bytes_and_overlaps() {
    let mut thread = ExecutionThread::new().unwrap();
    let legacy: Vec<_> = (0..4)
        .map(Lane::low)
        .chain((0..4).map(Lane::high))
        .collect();
    let rex: Vec<_> = (0..16).map(Lane::low).collect();
    let mut count = 0;
    for bank in [&legacy, &rex] {
        for &destination in bank {
            for &source in bank {
                for reverse in [false, true] {
                    let bytes = mov(destination, source, reverse);
                    let code = executable(Isa::X64, &bytes);
                    for value in [0, 1, 0x7f, 0x80, 0xff] {
                        let mut state = initial();
                        source.write(&mut state, 8, value);
                        let value = source.read(&state, 8);
                        let mut expected = after(&state, &bytes);
                        destination.write(&mut expected, 8, value);
                        // SAFETY: The finite register-to-register MOV has no guest memory access.
                        assert_eq!(
                            unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                        assert_frame(&state, &expected, 0);
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 MOV byte register lanes: {count} complete-Frame vectors");
}

#[test]
fn immediate_mov_distinguishes_high_bytes_from_same_encoding_with_rex() {
    let mut thread = ExecutionThread::new().unwrap();
    for destination in (0..4).map(Lane::high).chain((0..16).map(Lane::low)) {
        for group in [false, true] {
            for value in [0, 0x7f, 0x80, 0xff] {
                let mut bytes = Lane::prefixes(8, Lane::low(0), destination);
                if group {
                    bytes.extend([0xc6, 0xc0 | destination.encoded()]);
                } else {
                    bytes.push(0xb0 | destination.encoded());
                }
                bytes.push(value);
                let code = executable(Isa::X64, &bytes);
                let mut state = initial();
                let mut expected = after(&state, &bytes);
                destination.write(&mut expected, 8, u64::from(value));
                // SAFETY: The finite immediate MOV touches no guest memory.
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_frame(&state, &expected, 0);
            }
        }
    }
}

#[test]
fn same_gpr_high_and_low_byte_moves_read_the_original_lane() {
    let mut thread = ExecutionThread::new().unwrap();
    for register in 0..4 {
        for (destination, source) in [
            (Lane::high(register), Lane::low(register)),
            (Lane::low(register), Lane::high(register)),
        ] {
            let bytes = mov(destination, source, false);
            let code = executable(Isa::X64, &bytes);
            let mut state = initial();
            state.gpr[register as usize] = 0xfedc_ba98_7654_8123;
            let mut expected = after(&state, &bytes);
            destination.write(&mut expected, 8, source.read(&state, 8));
            // SAFETY: The register-only aliasing fragment terminates without memory access.
            assert_eq!(
                unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_frame(&state, &expected, 0);
        }
    }
}

#[test]
fn wide_immediate_moves_replace_the_whole_register_by_width_rules() {
    let mut thread = ExecutionThread::new().unwrap();
    let values = [
        0,
        1,
        0x7fff,
        0xffff,
        0x8000_0000,
        0xffff_fff0,
        0xfedc_1234,
        0x1234_5678_9abc_def0,
        0xffff_0000_0000_0000,
        0xffff_1234_ffff_ffff,
        u64::MAX,
    ];
    let mut count = 0;
    for register in 0..16u8 {
        let original = |gpr: u8| 0xa5a5_5a5a_0f0f_f0f0 ^ u64::from(gpr) << 56;
        let rex: &[u8] = if register >= 8 { &[0x41] } else { &[] };
        let wide = 0x48 | (register >> 3);
        let opcode = 0xb8 | (register & 7);
        for value in values {
            let low = (value as u32).to_le_bytes();
            let old = original(register);
            // B8+r id 与 C7 /0 id 写 32 位并清高半；REX.W C7 /0 id 符号扩展；
            // REX.W B8+r io 整值；66 B8+r iw 只合并低 16 位。
            let forms = [
                ([rex, &[opcode], &low].concat(), u64::from(value as u32)),
                (
                    [rex, &[0xc7, 0xc0 | (register & 7)], &low].concat(),
                    u64::from(value as u32),
                ),
                (
                    [&[wide, 0xc7, 0xc0 | (register & 7)][..], &low].concat(),
                    value as u32 as i32 as u64,
                ),
                ([&[wide, opcode][..], &value.to_le_bytes()].concat(), value),
                (
                    [&[0x66][..], rex, &[opcode], &low[..2]].concat(),
                    (old & !0xffff) | (value & 0xffff),
                ),
            ];
            for (bytes, result) in forms {
                let code = executable(Isa::X64, &bytes);
                let mut state = initial();
                for gpr in 0..16u8 {
                    state.gpr[usize::from(gpr)] = original(gpr);
                }
                let mut expected = after(&state, &bytes);
                expected.gpr[usize::from(register)] = result;
                // SAFETY: The finite immediate MOV touches no guest memory.
                assert_eq!(
                    unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "bytes={bytes:02x?}"
                );
                assert_frame(&state, &expected, 0);
                count += 1;
            }
        }
    }
    eprintln!("x64 MOV wide immediates: {count} complete-Frame vectors");
}

#[test]
fn rip_relative_lea_writes_the_full_next_pc_plus_displacement() {
    let mut thread = ExecutionThread::new().unwrap();
    for register in 0..16u8 {
        for displacement in [0i32, 8, -8, 0x1234_5678, -0x1234_5678, i32::MIN] {
            // REX.W(+B) 8D /r，modrm 00 reg 101 = [rip+disp32]。
            let mut bytes = vec![0x48 | (register >> 1 & 4), 0x8d, (register & 7) << 3 | 5];
            bytes.extend(displacement.to_le_bytes());
            let code = executable(Isa::X64, &bytes);
            let mut state = initial();
            let mut expected = after(&state, &bytes);
            expected.gpr[usize::from(register)] =
                (PC + bytes.len() as u64).wrapping_add(displacement as i64 as u64);
            // SAFETY: LEA 只计算地址，不访问 guest 内存。
            assert_eq!(
                unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough),
                "bytes={bytes:02x?}"
            );
            assert_frame(&state, &expected, 0);
        }
    }
}

#[test]
fn lea_forms_write_the_effective_address_by_operand_and_address_size() {
    let mut thread = ExecutionThread::new().unwrap();
    let value = |gpr: u8| 0x8123_4567_89ab_cdefu64.rotate_left(u32::from(gpr) * 5) ^ u64::from(gpr);
    let mut count = 0;
    for destination in [0u8, 3, 8, 15] {
        for base in [1u8, 5, 13, 3] {
            for index in [Some(2u8), Some(9), Some(base), None] {
                for scale in 0..4u8 {
                    for displacement in [0i32, 0x10, -0x10, 0x12345, -0x7fff_ffff] {
                        for (width, address32) in [(8, false), (4, false), (2, false), (8, true)] {
                            let mut bytes = Vec::new();
                            if width == 2 {
                                bytes.push(0x66);
                            }
                            if address32 {
                                bytes.push(0x67);
                            }
                            let index_field = index.unwrap_or(4);
                            let rex = u8::from(width == 8) << 3
                                | (destination >> 3) << 2
                                | (index_field >> 3) << 1
                                | base >> 3;
                            if rex != 0 {
                                bytes.push(0x40 | rex);
                            }
                            // ModRM mod=10（disp32）、rm=100（SIB）；SIB 的 index=100 表示无索引。
                            bytes.extend([
                                0x8d,
                                0x80 | (destination & 7) << 3 | 4,
                                scale << 6 | (index_field & 7) << 3 | (base & 7),
                            ]);
                            bytes.extend(displacement.to_le_bytes());
                            let code = executable(Isa::X64, &bytes);
                            let mut state = initial();
                            for gpr in 0..16u8 {
                                state.gpr[usize::from(gpr)] = value(gpr);
                            }
                            let mut address = value(base)
                                .wrapping_add(index.map_or(0, |index| value(index) << scale))
                                .wrapping_add(displacement as i64 as u64);
                            if address32 {
                                address &= u64::from(u32::MAX);
                            }
                            let mut expected = after(&state, &bytes);
                            let old = value(destination);
                            expected.gpr[usize::from(destination)] = match width {
                                8 => address,
                                4 => address & u64::from(u32::MAX),
                                _ => (old & !0xffff) | (address & 0xffff),
                            };
                            // SAFETY: LEA 只计算地址，不访问 guest 内存。
                            assert_eq!(
                                unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "bytes={bytes:02x?}"
                            );
                            assert_frame(&state, &expected, 0);
                            count += 1;
                        }
                    }
                }
            }
        }
    }
    eprintln!("x64 LEA forms: {count} complete-Frame vectors");
}
