use super::*;

#[test]
fn a64_integer_loads_preserve_other_registers() {
    let memory = Bytes::<64>(core::array::from_fn(|i| (i * 13 + 3) as u8));
    for (size, width) in [(0, 1), (1, 2), (2, 4), (3, 8)] {
        for target in [0, 1, 16, 17, 18, 27, 28, 31] {
            let word = 0x3940_0020u32 | (size << 30) | target;
            let code = executable(Isa::A64, &word.to_le_bytes());
            let mut state = frame(Isa::A64);
            state.gpr[1] = 7;
            let before = state.clone();
            let mut expected = [0u8; 8];
            expected[..width].copy_from_slice(&memory[7..7 + width]);
            assert_eq!(
                unsafe { run(&code, &mut state, memory.as_ptr() as u64) }.unwrap(),
                ExitKind::Fallthrough
            );
            for index in 0..31 {
                assert_eq!(
                    state.gpr[index],
                    if index == target as usize {
                        u64::from_le_bytes(expected)
                    } else {
                        before.gpr[index]
                    }
                );
            }
            assert_eq!(state.flags, before.flags);
            assert_eq!(state.q, before.q);
        }
    }
}

#[test]
fn protected_register_combinations_match_full_a64_state() {
    let mut arena = Arena::new(4 * 1024 * 1024).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let bank = [0u32, 1, 16, 17, 18, 27, 28, 30, 31];
    let mut emitted = Vec::new();
    let mut original = Vec::new();
    let mut tested = 0;
    for destination in bank {
        for left in bank {
            for right in bank {
                for addend in bank {
                    let word =
                        0x9b00_0000 | destination | (left << 5) | (right << 16) | (addend << 10);
                    let source = Source::new(Isa::A64, 0x1000, &word.to_le_bytes()[..]).unwrap();
                    let artifact = Arc::new(Compiler::compile(source, target()).unwrap());
                    if std::env::var_os("SHIM_EMIT_DIR").is_some() {
                        emitted.extend_from_slice(artifact.code());
                        original.extend_from_slice(&word.to_le_bytes());
                    }
                    let code = arena.publish(artifact).unwrap();
                    let mut state = frame(Isa::A64);
                    let before = state.clone();
                    let value = |index: u32| {
                        if index == 31 {
                            0
                        } else {
                            before.gpr[index as usize]
                        }
                    };
                    let expected = value(left)
                        .wrapping_mul(value(right))
                        .wrapping_add(value(addend));
                    assert_eq!(
                        unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    for index in 0..31 {
                        assert_eq!(
                            state.gpr[index],
                            if index == destination as usize {
                                expected
                            } else {
                                before.gpr[index]
                            },
                            "source {word:08x} guest x{index}"
                        );
                    }
                    assert_eq!(state.q, before.q);
                    assert_eq!(state.flags, before.flags);
                    assert_eq!(state.sp, before.sp);
                    assert_eq!(state.tls, before.tls);
                    tested += 1;
                }
            }
        }
    }
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("register-matrix.code"), emitted).unwrap();
        std::fs::write(directory.join("register-matrix.source"), original).unwrap();
    }
    println!(
        "MADD complete state: combinations={tested}; code_bytes={}",
        4 * 1024 * 1024 - arena.remaining()
    );
}
