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
