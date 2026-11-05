use super::*;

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
