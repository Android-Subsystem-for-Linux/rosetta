use super::*;
use crate::{
    backend::Compiler,
    source::{Isa, Source},
};

fn frame(isa: Isa) -> Frame {
    let mut frame = Frame::new(isa);
    frame.gpr = core::array::from_fn(|i| 0x1234_5678_0000_0000 | (i as u64 * 0x10101));
    frame.q = core::array::from_fn(|i| core::array::from_fn(|j| (i * 7 + j) as u8));
    frame.sp = 0x1234_abc0;
    frame.tls = [0x1111, 0x2222, 0x3333, 0x4444];
    frame
}

fn executable(isa: Isa, bytes: &[u8]) -> Executable {
    let source = Source::new(isa, 0x1000, bytes).unwrap();
    let artifact = Compiler::compile(source).unwrap();
    assert!(artifact.code().len().is_multiple_of(4));
    for point in artifact.state_points() {
        assert!(point.start <= point.end);
        assert!(point.end as usize <= artifact.code().len());
        assert!(point.guest_pc >= 0x1000);
    }
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        static INDEX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let index = INDEX.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::path::Path::new(&directory);
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(
            path.join(format!("{index:02}-{isa:?}.code")),
            artifact.code(),
        )
        .unwrap();
        std::fs::write(path.join(format!("{index:02}-{isa:?}.source")), bytes).unwrap();
        std::fs::write(
            path.join(format!("{index:02}-{isa:?}.points")),
            format!("{:#?}", artifact.state_points()),
        )
        .unwrap();
    }
    Arena::new(65536)
        .unwrap()
        .publish(Arc::new(artifact))
        .unwrap()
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
        unsafe { code.run(&mut state, 0) }.unwrap(),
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
    let mut memory = [0u8; 64];
    let before = state.clone();
    assert_eq!(
        unsafe { code.run(&mut state, memory.as_mut_ptr() as u64) }.unwrap(),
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
        unsafe { code.run(&mut state, 0) }.unwrap(),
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
    let mut memory = [0u8; 128];
    memory[17..25].copy_from_slice(&0xfedc_ba98_7654_3210u64.to_le_bytes());
    let before = state.clone();
    assert_eq!(
        unsafe { code.run(&mut state, memory.as_mut_ptr() as u64) }.unwrap(),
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
            unsafe { code.run(&mut state, 0) }.unwrap(),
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
    assert_eq!(unsafe { code.run(&mut state, 0) }.unwrap(), ExitKind::Call);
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
        unsafe { code.run(&mut state, 0) }.unwrap(),
        ExitKind::Fallthrough
    );
    for i in 0..16 {
        assert_eq!(state.q[0][i], before.q[0][i].wrapping_add(before.q[1][i]));
    }
    assert_eq!(state.q[1..], before.q[1..]);
    assert_eq!(state.gpr, before.gpr);
    assert_eq!(state.flags, before.flags);
}

#[test]
fn a64_integer_loads_preserve_other_registers() {
    let memory: [u8; 64] = core::array::from_fn(|i| (i * 13 + 3) as u8);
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
                unsafe { code.run(&mut state, memory.as_ptr() as u64) }.unwrap(),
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
fn arena_keeps_multiple_published_artifacts_alive_across_threads() {
    let mut arena = Arena::new(65536).unwrap();
    let mut executables = Vec::new();
    for value in [1, 2, 0xffff] {
        let bytes = (0xd280_0000u32 | (value << 5)).to_le_bytes();
        let artifact = Arc::new(
            Compiler::compile(Source::new(Isa::A64, 0x1000, &bytes[..]).unwrap()).unwrap(),
        );
        executables.push((value, arena.publish(artifact).unwrap()));
    }
    assert!(arena.remaining() < 65536);
    drop(arena);
    // 移动的是执行实例，Frame 和入口 ABI 不携带前一条原生线程的 TLS。
    std::thread::spawn(move || {
        for (value, code) in executables {
            let mut state = frame(Isa::A64);
            assert_eq!(
                unsafe { code.run(&mut state, 0) }.unwrap(),
                ExitKind::Fallthrough
            );
            assert_eq!(state.gpr[0], u64::from(value));
        }
    })
    .join()
    .unwrap();
}

#[test]
fn arena_budget_failure_does_not_consume_space_or_recompile() {
    let mut arena = Arena::new(65536).unwrap();
    let bytes: Vec<_> = [0x8b01_0000u32; 16384]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let artifact =
        Arc::new(Compiler::compile(Source::new(Isa::A64, 0, &bytes[..]).unwrap()).unwrap());
    assert!(artifact.code().len() > 65536);
    let error = arena
        .publish(artifact)
        .err()
        .expect("budget must reject oversized code");
    assert_eq!(error.kind(), std::io::ErrorKind::OutOfMemory);
    assert_eq!(arena.remaining(), 65536);
}
