//! 普通 syscall 在 Gum callout 内交接上游 systrap 现场，再直接续跑。

use std::{
    alloc::{Layout, alloc_zeroed, dealloc},
    sync::atomic::{AtomicPtr, AtomicU32, Ordering},
    time::{Duration, Instant},
};

use a64shim::{
    RosettaStalker, RosettaSyscallFrame, probe_abi as abi, rosetta_stalker_follow_current,
    rosetta_stalker_get_guest_tls, rosetta_stalker_init, rosetta_stalker_register_code,
    rosetta_stalker_set_guest_tls, rosetta_stalker_transform_count_probe,
    rosetta_stalker_unfollow_current,
};

static ACTIVE: AtomicPtr<RosettaStalker> = AtomicPtr::new(core::ptr::null_mut());

#[unsafe(naked)]
unsafe extern "C" fn guest_svc() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "ret");
}

unsafe extern "C" fn syscall(frame: *mut RosettaSyscallFrame, user: *mut core::ffi::c_void) {
    let frame = unsafe { &mut *frame };
    let ctx = user.cast::<abi::thread_context>();
    let state = unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ctx).state)) };
    unsafe {
        (*ctx).ptregs.regs = frame.x;
        (*ctx).ptregs.sp = frame.sp;
        (*ctx).ptregs.pc = frame.pc + 4;
        (*ctx).ptregs.pstate = frame.nzcv;
    }
    let mut tls = 0;
    assert_eq!(
        unsafe { rosetta_stalker_get_guest_tls(ACTIVE.load(Ordering::Acquire), &mut tls) },
        0
    );
    unsafe { (*ctx).tls = tls };
    state.store(
        abi::context_state_CONTEXT_STATE_SYSCALL_TRAP,
        Ordering::Release,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.load(Ordering::Acquire) != abi::context_state_CONTEXT_STATE_NONE {
        assert!(Instant::now() < deadline, "systrap reply timed out");
        std::thread::yield_now();
    }
    frame.x[0] = unsafe { (*ctx).ptregs.regs[0] };
}

fn main() {
    let layout = Layout::from_size_align(4096, 4096).unwrap();
    let region = unsafe { alloc_zeroed(layout) };
    assert!(!region.is_null());
    let ctx = region.cast::<abi::thread_context>();
    let stalker = rosetta_stalker_init(Some(syscall), ctx.cast());
    assert!(!stalker.is_null());
    ACTIVE.store(stalker, Ordering::Release);
    let start = guest_svc as *const () as u64;
    assert_eq!(
        unsafe { rosetta_stalker_register_code(stalker, start, 12) },
        0
    );
    assert_eq!(unsafe { rosetta_stalker_set_guest_tls(stalker, 0x123) }, 0);

    let address = ctx as usize;
    let sentry = std::thread::spawn(move || {
        let ctx = address as *mut abi::thread_context;
        let state = unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*ctx).state)) };
        for result in [101u64, 102, 103] {
            let deadline = Instant::now() + Duration::from_secs(5);
            while state.load(Ordering::Acquire) != abi::context_state_CONTEXT_STATE_SYSCALL_TRAP {
                assert!(Instant::now() < deadline, "systrap request timed out");
                std::thread::yield_now();
            }
            assert_eq!(unsafe { (*ctx).ptregs.pc }, start + 8);
            assert_eq!(unsafe { (*ctx).ptregs.regs[8] }, 172);
            assert_eq!(unsafe { (*ctx).tls }, 0x123);
            unsafe { (*ctx).ptregs.regs[0] = result };
            state.store(abi::context_state_CONTEXT_STATE_NONE, Ordering::Release);
        }
    });

    assert_eq!(unsafe { rosetta_stalker_follow_current(stalker) }, 0);
    let first = unsafe { guest_svc() };
    let second = unsafe { guest_svc() };
    let warm_compiles = unsafe { rosetta_stalker_transform_count_probe(stalker) };
    let third = unsafe { guest_svc() };
    let cached_compiles = unsafe { rosetta_stalker_transform_count_probe(stalker) };
    unsafe { rosetta_stalker_unfollow_current(stalker) };
    sentry.join().unwrap();
    println!("results={first},{second},{third} transforms={warm_compiles}->{cached_compiles}");
    assert_eq!((first, second, third), (101, 102, 103));
    assert_eq!(
        warm_compiles, cached_compiles,
        "third call was not a cached block hit"
    );
    unsafe { dealloc(region, layout) };
}
