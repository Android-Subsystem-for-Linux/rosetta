use super::*;
use crate::recovery::Pc;

#[test]
fn far_native_test_bit_branch_executes_both_paths_without_changing_flags() {
    // Explicit linear input tests native distance independently of Hosted's
    // source window. A64 TBZ can reach this guest target, but expansion cannot.
    let count = 4096;
    let mut words = vec![0x9100_0610; count]; // ADD x16,x16,#1.
    words[0] = 0x3600_0000 | ((count as u32 - 1) << 5); // TBZ w0,#0,end.
    words[count - 1] = 0xd400_0001;
    crate::runtime::tests::occupancy::occupy_all_gprs(&mut words);
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let source = Source::new(Isa::A64, 0x1000, bytes).unwrap();
    let artifact = Compiler::compile(source, target()).unwrap();
    // Use a protected register so the actual emitted body exceeds imm14 range.
    // If emission ever shrinks below it, adjust the explicit fixture, not limits.
    assert!(artifact.code().len() > 32768);
    capture(&artifact);
    let code = Arena::new(4 * 1024 * 1024)
        .unwrap()
        .publish(Arc::new(artifact))
        .unwrap();
    for taken in [false, true] {
        let mut state = frame(Isa::A64);
        state.pc = 0x1000;
        state.flags = 0xa5c3_6a91;
        state.gpr[0] = u64::from(!taken);
        let mut expected = state.clone();
        if !taken {
            expected.gpr[16] += count as u64 - 2;
        }
        expected.pc = 0x1000 + count as u64 * 4;
        expected.exit = ExitKind::Syscall.encode(4);
        assert_eq!(
            unsafe { run(&code, &mut state, 0) }.unwrap(),
            ExitKind::Syscall
        );
        assert_eq!(state, expected, "native far TBZ taken={taken}");
    }
}

#[test]
fn loop_heads_start_on_32_byte_boundaries_behind_nops_of_the_same_point() {
    // MOVZ x0,#2 与四条 ADD 让循环头落在需要填充的偏移；SUBS/B.NE 循环两圈。
    let words: [u32; 8] = [
        0xd280_0040,
        0x9100_0421,
        0x9100_0442,
        0x9100_0463,
        0x9100_0484,
        0xf100_0400,
        0x54ff_ffe1,
        0xd400_0001,
    ];
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let artifact =
        Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap();
    let words: Vec<_> = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    let nop = 0xd503_201f;
    let first = words.iter().position(|&word| word == nop).unwrap();
    let head = first
        + words[first..]
            .iter()
            .take_while(|&&word| word == nop)
            .count();
    assert_eq!(head * 4 % 32, 0, "loop head at {:#x}", head * 4);
    let padding = artifact
        .state_points()
        .iter()
        .find(|point| (point.start..point.end).contains(&(first as u32 * 4)))
        .unwrap();
    assert_eq!(padding.pc, Pc::Guest(0x1014));
    capture(&artifact);
    let code = Arena::new(1024 * 1024)
        .unwrap()
        .publish(Arc::new(artifact))
        .unwrap();
    let mut state = frame(Isa::A64);
    state.pc = 0x1000;
    let mut expected = state.clone();
    expected.gpr[0] = 0;
    for register in 1..5 {
        expected.gpr[register] += 1;
    }
    expected.flags = 0x6000_0000;
    expected.pc = 0x1020;
    expected.exit = ExitKind::Syscall.encode(4);
    // SAFETY: 两圈的寄存器循环以 SVC 结束，不访问 guest 内存。
    assert_eq!(
        unsafe { run(&code, &mut state, 0) }.unwrap(),
        ExitKind::Syscall
    );
    assert_eq!(state, expected);
}
