use super::*;

static RECEIVER: AtomicPtr<ThreadReceiver> = AtomicPtr::new(std::ptr::null_mut());
static DEPTH: AtomicUsize = AtomicUsize::new(0);
static MAX_DEPTH: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static EMPTY: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn handler(_signal: i32, _info: *mut libc::siginfo_t, _raw: *mut libc::c_void) {
    #[cfg(target_os = "android")]
    let errno = unsafe { libc::__errno() };
    #[cfg(target_os = "linux")]
    let errno = unsafe { libc::__errno_location() };
    let saved = unsafe { *errno };
    let depth = DEPTH.fetch_add(1, Ordering::Relaxed) + 1;
    MAX_DEPTH.fetch_max(depth, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
    if depth == 1 && unsafe { libc::raise(libc::SIGCHLD) } != 0 {
        FAILED.store(1, Ordering::Relaxed);
    }
    match unsafe { RECEIVER.load(Ordering::Acquire).as_ref() }.map(ThreadReceiver::drain) {
        Some(Drain::Read(count)) => {
            BYTES.fetch_add(count, Ordering::Relaxed);
        }
        Some(Drain::Empty) => {
            EMPTY.fetch_add(1, Ordering::Relaxed);
        }
        _ => {
            FAILED.store(2, Ordering::Relaxed);
        }
    }
    DEPTH.fetch_sub(1, Ordering::Relaxed);
    unsafe { *errno = saved };
}

#[test]
fn nodefer_reenters_the_native_handler_and_both_calls_use_the_receiver() {
    let name = "reentry::nodefer_reenters_the_native_handler_and_both_calls_use_the_receiver";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    let _mask = Mask::block();
    let mut old = unsafe { std::mem::zeroed() };
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_flags = libc::SA_SIGINFO | libc::SA_NODEFER;
    action.sa_sigaction = handler as *const () as usize;
    unsafe {
        assert_eq!(libc::sigemptyset(&mut action.sa_mask), 0);
        assert_eq!(libc::sigaction(libc::SIGCHLD, &action, &mut old), 0);
    }
    let pipe = Pipe::ordinary();
    let receiver = Box::into_raw(Box::new(ThreadReceiver::bind(pipe.read).unwrap()));
    RECEIVER.store(receiver, Ordering::Release);
    Pipe::write(&pipe.write, &[1]);
    Mask::unblock();
    let deadline = Instant::now() + Duration::from_secs(3);
    while CALLS.load(Ordering::Acquire) != 2 || DEPTH.load(Ordering::Acquire) != 0 {
        assert!(
            Instant::now() < deadline,
            "native SA_NODEFER did not reenter"
        );
        thread::yield_now();
    }
    let _detach = Mask::block();
    RECEIVER.store(std::ptr::null_mut(), Ordering::Release);
    unsafe { drop(Box::from_raw(receiver)) };
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGCHLD, &old, std::ptr::null_mut()) },
        0
    );
    assert_eq!(FAILED.load(Ordering::Relaxed), 0);
    assert_eq!(MAX_DEPTH.load(Ordering::Relaxed), 2);
    assert_eq!(BYTES.load(Ordering::Relaxed), 1);
    assert_eq!(EMPTY.load(Ordering::Relaxed), 1);
    // 强制了 handler 重入，但没有强制嵌套恰落在 drain 的机器指令中；
    // 不把此例冒称别名模型或任意嵌套深度的证明。
    println!("native SA_NODEFER depth=2; nested Read(1), outer Empty; no exact-PC injection");
    Fixture::complete();
}
