use super::*;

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
                "runtime::tests::host_signals::unrelated_host_signal_child",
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
                "runtime::tests::host_signals::running_host_signal_child",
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
