mod bridge_subpage;
mod packed;

use super::*;

#[test]
fn address_window_preserves_native_alignment_before_touching_the_frame() {
    let code = executable(Isa::A64, &0xd503_201fu32.to_le_bytes()); // NOP
    let mut thread = ExecutionThread::new().unwrap();
    let mut memory = Bytes([0u8; 64]);
    let base = memory.as_mut_ptr() as u64;
    assert!(base.is_multiple_of(32));
    for offset in [1, 8, 16, 31] {
        let mut state = frame(Isa::A64);
        let before = state.clone();
        let error = unsafe { thread.run(&code, &mut state, base + offset) }.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(state, before);
    }
    for window in [0, base] {
        let mut state = frame(Isa::A64);
        assert_eq!(
            unsafe { thread.run(&code, &mut state, window) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough),
        );
    }
}

#[test]
fn a64_loop_preserves_full_frame_and_returns_syscall() {
    // add x0,x0,x1; subs x2,x2,#1; b.ne -8; svc #0
    let words = [0x8b01_0000u32, 0xf100_0442, 0x54ff_ffc1, 0xd400_0001];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let code = executable(Isa::A64, &bytes);
    let mut state = frame(Isa::A64);
    state.gpr[0] = 7;
    state.gpr[1] = 3;
    state.gpr[2] = 100;
    let before = state.clone();
    assert_eq!(
        unsafe { run(&code, &mut state, 0) }.unwrap(),
        ExitKind::Syscall
    );
    assert_eq!(state.gpr[0], 307);
    assert_eq!(state.gpr[1], 3);
    assert_eq!(state.gpr[2], 0);
    assert_eq!(state.gpr[3..], before.gpr[3..]);
    assert_eq!(state.flags, 0x6000_0000);
    assert_eq!(state.pc, 0x1010);
    assert_eq!(state.sp, before.sp);
    assert_eq!(state.q, before.q);
    assert_eq!(state.tls, before.tls);
    assert_eq!((state.fpcr, state.fpsr), (before.fpcr, before.fpsr));
}

#[test]
fn a64_virtual_tls_and_reserved_register_memory() {
    // mrs x16,tpidr_el0; msr tpidr_el0,x18; mrs x0,tpidrro_el0; str x16,[x1]
    let words = [0xd53b_d050u32, 0xd51b_d052, 0xd53b_d060, 0xf900_0030];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let code = executable(Isa::A64, &bytes);
    let mut state = frame(Isa::A64);
    state.gpr[1] = 7;
    let mut memory = Bytes([0u8; 64]);
    let before = state.clone();
    assert_eq!(
        unsafe { run(&code, &mut state, memory.as_mut_ptr() as u64) }.unwrap(),
        ExitKind::Fallthrough
    );
    assert_eq!(state.gpr[16], before.tls[0]);
    assert_eq!(state.tls[0], before.gpr[18]);
    assert_eq!(state.gpr[0], before.tls[1]);
    assert_eq!(
        u64::from_le_bytes(memory[7..15].try_into().unwrap()),
        before.tls[0]
    );
    assert_eq!(state.q, before.q);
    assert_eq!(state.gpr[18], before.gpr[18]);
}

#[test]
fn x64_loop_executes_final_a64_without_runtime_backedges() {
    // add rax,rbx; sub rcx,1; jne start
    let code = executable(
        Isa::X64,
        &[0x48, 0x01, 0xd8, 0x48, 0x83, 0xe9, 0x01, 0x75, 0xf7],
    );
    let mut state = frame(Isa::X64);
    state.gpr[0] = 7;
    state.gpr[3] = 3;
    state.gpr[1] = 100;
    state.flags = 0x202;
    let before = state.clone();
    assert_eq!(
        unsafe { run(&code, &mut state, 0) }.unwrap(),
        ExitKind::Fallthrough
    );
    assert_eq!(state.gpr[0], 307);
    assert_eq!(state.gpr[1], 0);
    assert_eq!(state.gpr[2..16], before.gpr[2..16]);
    assert_eq!(state.flags, 0x246);
    assert_eq!(state.q, before.q);
    assert_eq!(state.sp, before.sp);
    assert_eq!(state.tls, before.tls);
    assert_eq!(state.pc, 0x1009);
}

#[test]
fn x64_virtual_segments_allow_unaligned_memory() {
    // mov rax,fs:[rbx]; mov gs:[rcx+rdx*4+5],rax
    let code = executable(
        Isa::X64,
        &[0x64, 0x48, 0x8b, 0x03, 0x65, 0x48, 0x89, 0x44, 0x91, 0x05],
    );
    let mut state = frame(Isa::X64);
    state.gpr[3] = 1;
    state.gpr[1] = 4;
    state.gpr[2] = 3;
    state.tls[2] = 16;
    state.tls[3] = 64;
    let mut memory = Bytes([0u8; 128]);
    memory[17..25].copy_from_slice(&0xfedc_ba98_7654_3210u64.to_le_bytes());
    let before = state.clone();
    assert_eq!(
        unsafe { run(&code, &mut state, memory.as_mut_ptr() as u64) }.unwrap(),
        ExitKind::Fallthrough
    );
    assert_eq!(state.gpr[0], 0xfedc_ba98_7654_3210);
    assert_eq!(memory[85..93], memory[17..25]);
    assert_eq!(state.gpr[1..16], before.gpr[1..16]);
    assert_eq!(state.flags, before.flags);
    assert_eq!(state.q, before.q);
}

#[test]
fn x64_subregister_writes_follow_x86_rules() {
    for (bytes, expected) in [
        (&[0xb0, 0x7f][..], 0x1234_5678_0000_007f),
        (&[0x66, 0xb8, 0x34, 0x12][..], 0x1234_5678_0000_1234),
        (&[0xb8, 0x21, 0x43, 0x65, 0x87][..], 0x8765_4321),
    ] {
        let code = executable(Isa::X64, bytes);
        let mut state = frame(Isa::X64);
        assert_eq!(
            unsafe { run(&code, &mut state, 0) }.unwrap(),
            ExitKind::Fallthrough
        );
        assert_eq!(state.gpr[0], expected);
    }
}

#[test]
fn a64_indirect_call_reads_old_lr_before_writing_return_address() {
    let code = executable(Isa::A64, &0xd63f_03c0u32.to_le_bytes());
    let mut state = frame(Isa::A64);
    let target = state.gpr[30];
    assert_eq!(
        unsafe { run(&code, &mut state, 0) }.unwrap(),
        ExitKind::Call
    );
    assert_eq!(state.pc, target);
    assert_eq!(state.gpr[30], 0x1004);
}

#[test]
fn a64_vector_data_processing_uses_native_instruction() {
    // add v0.16b,v0.16b,v1.16b
    let code = executable(Isa::A64, &0x4e21_8400u32.to_le_bytes());
    let mut state = frame(Isa::A64);
    let before = state.clone();
    assert_eq!(
        unsafe { run(&code, &mut state, 0) }.unwrap(),
        ExitKind::Fallthrough
    );
    for i in 0..16 {
        assert_eq!(state.q[0][i], before.q[0][i].wrapping_add(before.q[1][i]));
    }
    assert_eq!(state.q[1..], before.q[1..]);
    assert_eq!(state.gpr, before.gpr);
    assert_eq!(state.flags, before.flags);
}
