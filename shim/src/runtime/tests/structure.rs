use super::*;

fn architectural_eq(actual: &Frame, expected: &Frame) {
    assert_eq!(actual.gpr, expected.gpr);
    assert_eq!(actual.sp, expected.sp);
    assert_eq!(actual.pc, expected.pc);
    assert_eq!(actual.flags, expected.flags);
    assert_eq!(actual.q, expected.q);
    assert_eq!(actual.tls, expected.tls);
    assert_eq!((actual.fpcr, actual.fpsr), (expected.fpcr, expected.fpsr));
}

fn execute(word: u32, state: &mut Frame, window: u64) {
    let code = executable(Isa::A64, &word.to_le_bytes());
    assert_eq!(
        unsafe { run(&code, state, window) }.unwrap(),
        ExitKind::Fallthrough,
        "{word:08x}"
    );
}

fn finish(before: &Frame) -> Frame {
    let mut expected = before.clone();
    expected.pc = 0x1004;
    expected
}

#[test]
fn multiple_structures_load_store_and_writeback_match_architecture() {
    let mut memory = Bytes::<256>(core::array::from_fn(|i| (i * 37 + 11) as u8));
    let window = memory.as_mut_ptr() as u64;

    // ld1 {v0.16b}, [x1]
    let mut state = frame(Isa::A64);
    state.gpr[1] = 3;
    let before = state.clone();
    execute(0x4c40_7020, &mut state, window);
    let mut expected = finish(&before);
    expected.q[0].copy_from_slice(&memory[3..19]);
    architectural_eq(&state, &expected);

    // ld2 {v4.8h, v5.8h}, [x5], #32
    let mut state = frame(Isa::A64);
    state.gpr[5] = 8;
    let before = state.clone();
    execute(0x4cdf_84a4, &mut state, window);
    let mut expected = finish(&before);
    expected.gpr[5] += 32;
    for lane in 0..8 {
        expected.q[4][lane * 2..lane * 2 + 2].copy_from_slice(&memory[8 + lane * 4..10 + lane * 4]);
        expected.q[5][lane * 2..lane * 2 + 2]
            .copy_from_slice(&memory[10 + lane * 4..12 + lane * 4]);
    }
    architectural_eq(&state, &expected);

    // st4 {v0.8b, v1.8b, v2.8b, v3.8b}, [x9], #32
    let mut state = frame(Isa::A64);
    state.gpr[9] = 16;
    let before = state.clone();
    let original = memory.0;
    execute(0x0c9f_0120, &mut state, window);
    let mut expected = finish(&before);
    expected.gpr[9] += 32;
    architectural_eq(&state, &expected);
    let mut expected_memory = original;
    for lane in 0..8 {
        for register in 0..4 {
            expected_memory[16 + lane * 4 + register] = before.q[register][lane];
        }
    }
    assert_eq!(memory.0, expected_memory);

    // ld1 {v30.2d, v31.2d, v0.2d, v1.2d}, [sp], x3
    let mut state = frame(Isa::A64);
    state.sp = 32;
    state.gpr[3] = 48;
    let before = state.clone();
    execute(0x4cc3_2ffe, &mut state, window);
    let mut expected = finish(&before);
    expected.sp += 48;
    for (offset, register) in [30, 31, 0, 1].into_iter().enumerate() {
        expected.q[register].copy_from_slice(&memory[32 + offset * 16..48 + offset * 16]);
    }
    architectural_eq(&state, &expected);
}

#[test]
fn single_lanes_preserve_other_lanes_and_use_the_original_index() {
    let mut memory = Bytes::<256>(core::array::from_fn(|i| (i * 53 + 7) as u8));
    let window = memory.as_mut_ptr() as u64;

    // ld1 {v7.b}[15], [x3]
    let mut state = frame(Isa::A64);
    state.gpr[3] = 5;
    let before = state.clone();
    execute(0x4d40_1c67, &mut state, window);
    let mut expected = finish(&before);
    expected.q[7][15] = memory[5];
    architectural_eq(&state, &expected);

    // st1 {v7.d}[1], [x3], #8
    let mut state = frame(Isa::A64);
    state.gpr[3] = 12;
    let before = state.clone();
    let original = memory.0;
    execute(0x4d9f_8467, &mut state, window);
    let mut expected = finish(&before);
    expected.gpr[3] += 8;
    architectural_eq(&state, &expected);
    let mut expected_memory = original;
    expected_memory[12..20].copy_from_slice(&before.q[7][8..16]);
    assert_eq!(memory.0, expected_memory);

    // ld3 {v1.s, v2.s, v3.s}[2], [x4], x6
    let mut state = frame(Isa::A64);
    state.gpr[4] = 20;
    state.gpr[6] = 40;
    let before = state.clone();
    execute(0x4dc6_a081, &mut state, window);
    let mut expected = finish(&before);
    expected.gpr[4] += 40;
    for (lane, vector) in expected.q[1..=3].iter_mut().enumerate() {
        let start = 20 + lane * 4;
        vector[8..12].copy_from_slice(&memory[start..start + 4]);
    }
    architectural_eq(&state, &expected);
}

#[test]
fn replicated_loads_fill_whole_vectors_and_support_reserved_registers() {
    let memory = Bytes::<256>(core::array::from_fn(|i| (i * 29 + 19) as u8));
    let window = memory.as_ptr() as u64;

    // ld4r {v0.2d, v1.2d, v2.2d, v3.2d}, [x2], #32
    let mut state = frame(Isa::A64);
    state.gpr[2] = 6;
    let before = state.clone();
    execute(0x4dff_ec40, &mut state, window);
    let mut expected = finish(&before);
    expected.gpr[2] += 32;
    for (register, vector) in expected.q[..4].iter_mut().enumerate() {
        let start = 6 + register * 8;
        vector[..8].copy_from_slice(&memory[start..start + 8]);
        vector[8..].copy_from_slice(&memory[start..start + 8]);
    }
    architectural_eq(&state, &expected);

    // ld1r {v0.16b}, [x16], x17：基址与索引都从 Frame 读取，提交 guest x16。
    let mut state = frame(Isa::A64);
    state.gpr[16] = 9;
    state.gpr[17] = 24;
    let before = state.clone();
    execute(0x4dd1_c200, &mut state, window);
    let mut expected = finish(&before);
    expected.gpr[16] += 24;
    expected.q[0] = [memory[9]; 16];
    architectural_eq(&state, &expected);
}
