use super::*;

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
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert!(fault.native_pc.is_some());
    assert_eq!(fault.address(), 0);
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
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(fault.address(), 0);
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
        .publish(Arc::new(Compiler::compile(source, target()).unwrap()))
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
fn concurrent_faults_keep_thread_identity_and_reuse_registry_slots() {
    let source = Source::new(Isa::A64, 0x1000, &0x9b1b_7230u32.to_le_bytes()[..]).unwrap();
    let artifact = Compiler::compile(source, target()).unwrap();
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
                assert_eq!(fault.signal(), libc::SIGTRAP);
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
