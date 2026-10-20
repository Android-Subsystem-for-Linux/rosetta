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
        if let crate::recovery::Pc::Guest(pc) = point.pc {
            assert!(pc >= 0x1000);
        }
    }
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        static INDEX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let index = INDEX.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::path::Path::new(&directory);
        std::fs::create_dir_all(path).unwrap();
        // 子进程也继承报告目录，进程内计数不能防止它覆盖父进程发射物。
        let stem = format!("{}-{index:02}-{isa:?}", std::process::id());
        std::fs::write(path.join(format!("{stem}.code")), artifact.code()).unwrap();
        std::fs::write(path.join(format!("{stem}.source")), bytes).unwrap();
        std::fs::write(
            path.join(format!("{stem}.points")),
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
    let mut memory = [0u8; 64];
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
    let mut memory = [0u8; 128];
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
                unsafe { run(&code, &mut state, 0) }.unwrap(),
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

unsafe fn run(code: &Executable, state: &mut Frame, window: u64) -> io::Result<ExitKind> {
    let result = unsafe { ExecutionThread::new()?.run(code, state, window) }?;
    match result {
        Stop::Boundary(kind) => Ok(kind),
        Stop::Fault(fault) => Err(io::Error::other(format!("unexpected fault {fault:?}"))),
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
                    let artifact = Arc::new(Compiler::compile(source).unwrap());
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

#[test]
fn synchronous_fault_returns_to_caller_and_thread_can_run_again() {
    let code = executable(Isa::A64, &0xf940_0020u32.to_le_bytes());
    let mut thread = ExecutionThread::new().unwrap();
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let memory = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(memory, libc::MAP_FAILED);
    let mut state = frame(Isa::A64);
    state.gpr[1] = 0;
    let before = state.clone();
    #[cfg(target_os = "android")]
    unsafe {
        *libc::__errno() = libc::ENOENT;
    }
    let stop = unsafe { thread.run(&code, &mut state, memory as u64) }.unwrap();
    let Stop::Fault(fault) = stop else {
        panic!("expected recovered fault")
    };
    #[cfg(target_os = "android")]
    assert_eq!(unsafe { *libc::__errno() }, libc::ENOENT);
    assert_eq!(fault.signal, libc::SIGSEGV);
    assert!(fault.native_pc.is_some());
    assert_eq!(fault.address, 0);
    assert_eq!(state.pc, 0x1000);
    assert_eq!(state.gpr, before.gpr);
    assert_eq!(state.q, before.q);
    assert_eq!(state.sp, before.sp);
    assert_eq!(state.tls, before.tls);
    assert_eq!(state.flags, before.flags);
    assert_eq!(
        unsafe { libc::mprotect(memory, page, libc::PROT_READ | libc::PROT_WRITE) },
        0
    );
    unsafe {
        memory.cast::<u64>().write(0xfeed_beef_1234_5678);
    }
    assert_eq!(
        unsafe { thread.run(&code, &mut state, memory as u64) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0], 0xfeed_beef_1234_5678);
    assert_eq!(unsafe { libc::munmap(memory, page) }, 0);
}

#[test]
fn unrelated_host_signal_child() {
    let Ok(mode) = std::env::var("SHIM_SIGNAL_CHILD") else {
        return;
    };
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    unsafe extern "C" fn previous(_signal: i32) {
        CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    unsafe extern "C" fn previous_breakpoint(
        _signal: i32,
        _info: *mut libc::siginfo_t,
        raw: *mut libc::c_void,
    ) {
        CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            (*raw.cast::<libc::ucontext_t>()).uc_mcontext.pc += 4;
        }
    }
    if mode == "unregistered" {
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_sigaction = previous_breakpoint as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGTRAP, &action, std::ptr::null_mut()),
                0
            );
        }
        let _thread = ExecutionThread::new().unwrap();
        std::thread::spawn(|| unsafe { core::arch::asm!("brk #0") })
            .join()
            .unwrap();
        assert_eq!(CALLS.load(std::sync::atomic::Ordering::Relaxed), 1);
        return;
    }
    if mode == "custom" {
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_sigaction = previous as *const () as usize;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGTRAP, &action, std::ptr::null_mut()),
                0
            );
        }
        let _thread = ExecutionThread::new().unwrap();
        assert_eq!(unsafe { libc::raise(libc::SIGTRAP) }, 0);
        assert_eq!(CALLS.load(std::sync::atomic::Ordering::Relaxed), 1);
    } else {
        let _thread = ExecutionThread::new().unwrap();
        unsafe {
            libc::raise(libc::SIGILL);
        }
        panic!("default fatal disposition was swallowed");
    }
}

#[test]
fn unrelated_host_signals_keep_original_dispositions() {
    use std::os::unix::process::ExitStatusExt;
    for mode in ["custom", "default", "unregistered"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::tests::unrelated_host_signal_child",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("SHIM_SIGNAL_CHILD", mode)
            .output()
            .unwrap();
        if mode != "default" {
            assert!(
                output.status.success(),
                "{:?} {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        } else {
            assert_eq!(output.status.signal(), Some(libc::SIGILL));
        }
    }
}

#[test]
fn execution_thread_registration_rejects_duplicates_and_clears_tls_on_drop() {
    let first = ExecutionThread::new().unwrap();
    assert!(ExecutionThread::new().is_err());
    drop(first);
    let second = ExecutionThread::new().unwrap();
    assert!(ExecutionThread::new().is_err());
    drop(second);
    let _third = ExecutionThread::new().unwrap();
}

#[test]
fn a64_sp_memory_alignment_matches_native_without_changing_flags_or_storing_on_fault() {
    #[repr(align(16))]
    struct Memory([u8; 128]);
    for word in [0xf940_03e0u32, 0xf900_03e0, 0xf940_07e0] {
        let code = executable(Isa::A64, &word.to_le_bytes());
        let mut thread = ExecutionThread::new().unwrap();
        for offset in 0..16 {
            let mut memory = Memory([0x5a; 128]);
            let mut state = frame(Isa::A64);
            state.sp = offset;
            state.flags = 0x9000_0000;
            let before = state.clone();
            let stop =
                unsafe { thread.run(&code, &mut state, memory.0.as_mut_ptr() as u64) }.unwrap();
            assert_eq!(state.flags, before.flags);
            assert_eq!(state.sp, before.sp);
            assert_eq!(state.q, before.q);
            assert_eq!(state.tls, before.tls);
            if offset == 0 {
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                assert_eq!(state.pc, 0x1004);
                if word == 0xf900_03e0 {
                    assert_eq!(&memory.0[..8], &before.gpr[0].to_le_bytes());
                } else {
                    assert_eq!(state.gpr[0], 0x5a5a_5a5a_5a5a_5a5a);
                }
            } else {
                let Stop::Fault(fault) = stop else {
                    panic!("unaligned SP must fault before access")
                };
                assert_eq!(fault.signal, libc::SIGBUS);
                assert_eq!(fault.code, libc::BUS_ADRALN);
                assert_eq!(fault.address, offset);
                assert_eq!(fault.native_pc, None);
                assert_eq!(state.pc, 0x1000);
                assert_eq!(state.gpr, before.gpr);
                assert_eq!(memory.0, [0x5a; 128]);
            }
        }
    }
}

#[test]
fn a64_sp_alignment_proof_rechecks_writes_and_branch_entries() {
    for (words, sp, x0, x1, expected_pc, expected_sp) in [
        (
            vec![0xf940_03e0, 0x9100_003f, 0xf900_03e2],
            0,
            0,
            8,
            0x1008,
            8,
        ),
        (
            vec![0xb500_0040, 0xf940_03e2, 0xf900_03e1],
            8,
            1,
            0x1234,
            0x1008,
            8,
        ),
        (
            vec![0xf940_03e0, 0x9100_07ff, 0xf900_03e2],
            0,
            0,
            0,
            0x1008,
            1,
        ),
        (
            vec![0xf940_03e0, 0x8b30_63ff, 0xf900_03e2],
            0,
            0,
            0,
            0x1008,
            1,
        ),
    ] {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = executable(Isa::A64, &bytes);
        let mut memory = [0x5au8; 128];
        let mut state = frame(Isa::A64);
        state.sp = sp;
        state.gpr[0] = x0;
        state.gpr[1] = x1;
        state.gpr[16] = 1;
        state.flags = 0xa000_0000;
        let stop = unsafe {
            ExecutionThread::new()
                .unwrap()
                .run(&code, &mut state, memory.as_mut_ptr() as u64)
        }
        .unwrap();
        let Stop::Fault(fault) = stop else {
            panic!("expected SP alignment fault")
        };
        assert_eq!(fault.signal, libc::SIGBUS);
        assert_eq!(fault.address, expected_sp);
        assert_eq!(state.pc, expected_pc);
        assert_eq!(state.sp, expected_sp);
        assert_eq!(state.flags, 0xa000_0000);
        assert_eq!(memory, [0x5a; 128]);
    }
    // 对齐只约束语义上的 SP。普通 GPR=8 以及暂时不齐后恢复 SP 都合法。
    for (words, sp, final_sp) in [
        (vec![0xf940_0020], 8, 8),
        (vec![0x9100_07ff, 0xd100_07ff, 0xf940_03e0], 0, 0),
        (vec![0xf940_03e0, 0x9100_43ff, 0xf940_03e2], 0, 16),
        (vec![0xf940_03e0, 0x1100_43ff, 0xf940_03e2], 0, 16),
    ] {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = executable(Isa::A64, &bytes);
        let mut memory = [0x5au8; 128];
        let mut state = frame(Isa::A64);
        state.sp = sp;
        state.gpr[1] = 8;
        assert_eq!(
            unsafe { run(&code, &mut state, memory.as_mut_ptr() as u64) }.unwrap(),
            ExitKind::Fallthrough
        );
        assert_eq!(state.gpr[0], 0x5a5a_5a5a_5a5a_5a5a);
        assert_eq!(state.sp, final_sp);
    }
}

#[test]
fn running_host_signal_child() {
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
    let Ok(mode) = std::env::var("SHIM_RUNNING_SIGNAL_CHILD") else {
        return;
    };
    static ENTRY: AtomicU64 = AtomicU64::new(0);
    static INSIDE: AtomicUsize = AtomicUsize::new(0);
    static CODE: AtomicI32 = AtomicI32::new(0);
    static FATAL: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn previous(
        _signal: i32,
        info: *mut libc::siginfo_t,
        raw: *mut libc::c_void,
    ) {
        let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
        if context.uc_mcontext.pc == ENTRY.load(Ordering::Relaxed) {
            CODE.store(unsafe { (*info).si_code }, Ordering::Relaxed);
            INSIDE.fetch_add(1, Ordering::Relaxed);
            if FATAL.load(Ordering::Relaxed) {
                // SIGILL 在本 handler 的 mask 中，返回生成码时才递送。
                // 这保证默认终止同样在生成码内接受检验。
                unsafe {
                    libc::raise(libc::SIGILL);
                }
            } else {
                context.uc_mcontext.regs[0] = 0;
            }
        }
    }
    let signals = [
        libc::SIGSEGV,
        libc::SIGBUS,
        libc::SIGILL,
        libc::SIGFPE,
        libc::SIGTRAP,
    ];
    for signal in signals {
        if mode == "default" && signal != libc::SIGTRAP {
            continue;
        }
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_sigaction = previous as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            for blocked in signals {
                libc::sigaddset(&mut action.sa_mask, blocked);
            }
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    FATAL.store(mode == "default", Ordering::Relaxed);
    // cbnz x0, .; svc #0。原 handler 修改原生 x0 后才会离开循环。
    let bytes: Vec<_> = [0xb500_0000u32, 0xd400_0001]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let code = executable(Isa::A64, &bytes);
    ENTRY.store(
        code.mapping.execute.as_ptr() as u64 + code.offset as u64,
        Ordering::Relaxed,
    );
    let mut thread = ExecutionThread::new().unwrap();
    let owner = unsafe { libc::pthread_self() };
    for signal in signals {
        if mode == "default" && signal != libc::SIGTRAP {
            continue;
        }
        INSIDE.store(0, Ordering::Relaxed);
        let done = Arc::new(AtomicBool::new(false));
        let sender_done = Arc::clone(&done);
        let sender = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            while !sender_done.load(Ordering::Acquire) {
                assert_eq!(unsafe { libc::pthread_kill(owner, signal) }, 0);
                if started.elapsed() > std::time::Duration::from_secs(5) {
                    std::process::abort();
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        });
        let mut state = frame(Isa::A64);
        state.gpr[0] = 1;
        let before = state.clone();
        let stop = unsafe { thread.run(&code, &mut state, 0) };
        done.store(true, Ordering::Release);
        sender.join().unwrap();
        assert_eq!(stop.unwrap(), Stop::Boundary(ExitKind::Syscall));
        assert_eq!(INSIDE.load(Ordering::Relaxed), 1);
        assert_eq!(CODE.load(Ordering::Relaxed), libc::SI_TKILL);
        assert_eq!(state.gpr[0], 0);
        assert_eq!(state.gpr[1..], before.gpr[1..]);
        assert_eq!(state.q, before.q);
        assert_eq!(state.flags, before.flags);
        assert_eq!(state.pc, 0x1008);
        println!("host signal={signal} reached original handler inside translated loop");
    }
}

#[test]
fn host_async_signals_during_translated_loop_keep_original_dispositions() {
    use std::os::unix::process::ExitStatusExt;
    for mode in ["custom", "default"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::tests::running_host_signal_child",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("SHIM_RUNNING_SIGNAL_CHILD", mode)
            .output()
            .unwrap();
        if mode == "custom" {
            assert!(
                output.status.success(),
                "{:?} {} {}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            print!("{}", String::from_utf8_lossy(&output.stdout));
        } else {
            assert_eq!(output.status.signal(), Some(libc::SIGILL));
        }
    }
}

#[test]
fn x64_fault_materializes_flags_and_resumes_without_repeating_arithmetic() {
    let code = executable(Isa::X64, &[0x48, 0x01, 0xd8, 0x48, 0x8b, 0x11, 0x0f, 0x05]);
    let mut thread = ExecutionThread::new().unwrap();
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let memory = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(memory, libc::MAP_FAILED);
    let mut state = frame(Isa::X64);
    state.gpr[0] = u64::MAX;
    state.gpr[3] = 1;
    state.gpr[1] = 0;
    state.flags = 0x202;
    let before = state.clone();
    let Stop::Fault(fault) = unsafe { thread.run(&code, &mut state, memory as u64) }.unwrap()
    else {
        panic!("expected x64 fault")
    };
    assert_eq!(fault.signal, libc::SIGSEGV);
    assert_eq!(fault.address, 0);
    assert_eq!(state.pc, 0x1003);
    assert_eq!(state.gpr[0], 0);
    assert_eq!(state.flags, 0x257);
    assert_eq!(state.gpr[1], 0);
    assert_eq!(state.gpr[11], before.gpr[11]);
    assert_eq!(state.q, before.q);
    assert_eq!(
        unsafe { libc::mprotect(memory, page, libc::PROT_READ | libc::PROT_WRITE) },
        0
    );
    unsafe {
        memory.cast::<u64>().write(0x1234);
    }
    let source = Source::new(Isa::X64, state.pc, &[0x48, 0x8b, 0x11, 0x0f, 0x05][..]).unwrap();
    let resume = Arena::new(65536)
        .unwrap()
        .publish(Arc::new(Compiler::compile(source).unwrap()))
        .unwrap();
    assert_eq!(
        unsafe { thread.run(&resume, &mut state, memory as u64) }.unwrap(),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(state.gpr[0], 0);
    assert_eq!(state.gpr[2], 0x1234);
    assert_eq!(state.flags, 0x257);
    assert_eq!(state.pc, 0x1008);
    assert_eq!(state.gpr[1], 0x1008);
    assert_eq!(state.gpr[11], 0x257);
    assert_eq!(unsafe { libc::munmap(memory, page) }, 0);
}

#[test]
fn concurrent_faults_keep_thread_identity_and_reuse_registry_slots() {
    let source = Source::new(Isa::A64, 0x1000, &0x9b1b_7230u32.to_le_bytes()[..]).unwrap();
    let artifact = Compiler::compile(source).unwrap();
    let position = artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .position(|word| u32::from_le_bytes(*word) & 0xff00_0000 == 0x9b00_0000)
        .unwrap()
        * 4;
    let artifact = Arc::new(artifact.with_trap(position));
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("concurrent-signal.code"), artifact.code()).unwrap();
        std::fs::write(
            directory.join("concurrent-signal.points"),
            format!("{:#?}", artifact.state_points()),
        )
        .unwrap();
    }
    let code = Arc::new(Arena::new(65536).unwrap().publish(artifact).unwrap());
    let mut high_water = 0;
    for wave in 0..2 {
        let barrier = Arc::new(std::sync::Barrier::new(130));
        let mut threads = Vec::new();
        for index in 0..129 {
            let code = Arc::clone(&code);
            let barrier = Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                let mut thread = ExecutionThread::new().unwrap();
                let mut state = frame(Isa::A64);
                state.gpr[0] = index + wave * 1000;
                state.gpr[1] = !state.gpr[0];
                let before = state.clone();
                barrier.wait();
                let Stop::Fault(fault) = unsafe { thread.run(&code, &mut state, 0) }.unwrap()
                else {
                    panic!("expected breakpoint")
                };
                assert_eq!(fault.signal, libc::SIGTRAP);
                assert_eq!(state.pc, 0x1000);
                assert_eq!(state.gpr, before.gpr);
                assert_eq!(state.q, before.q);
                assert_eq!(state.flags, before.flags);
                assert_eq!(state.sp, before.sp);
            }));
        }
        barrier.wait();
        for thread in threads {
            thread.join().unwrap();
        }
        let count = signal::Registration::slot_count();
        if wave == 0 {
            assert!(count >= 129);
            high_water = count;
        } else {
            assert_eq!(count, high_water);
        }
    }
    println!(
        "concurrent native fault owners=129 registry_high_water={high_water}; second wave reused slots"
    );
}
