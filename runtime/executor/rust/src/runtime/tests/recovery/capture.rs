use super::*;
use crate::runtime::tests::target;
use std::{
    fs::OpenOptions,
    os::fd::AsRawFd,
    sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering},
};

static ARTIFACT: AtomicPtr<Artifact> = AtomicPtr::new(std::ptr::null_mut());
static FRAME: AtomicPtr<Frame> = AtomicPtr::new(std::ptr::null_mut());
static CODE: AtomicU64 = AtomicU64::new(0);
static OUTPUT: AtomicI32 = AtomicI32::new(-1);

unsafe extern "C" fn capture(signo: i32, _info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    let Some(artifact) = (unsafe { ARTIFACT.load(Ordering::Relaxed).as_ref() }) else {
        unsafe {
            libc::_exit(90);
        }
    };
    let Some(saved) = (unsafe { FRAME.load(Ordering::Relaxed).as_ref() }) else {
        unsafe {
            libc::_exit(91);
        }
    };
    let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
    let Ok(native) = context::SignalContext::new(context).capture() else {
        unsafe {
            libc::_exit(92);
        }
    };
    let Some(offset) = native
        .pc
        .checked_sub(CODE.load(Ordering::Relaxed))
        .and_then(|n| u32::try_from(n).ok())
    else {
        unsafe {
            libc::_exit(93);
        }
    };
    let Ok(recovered) = artifact.recover(offset, &native, saved, false) else {
        unsafe {
            libc::_exit(94);
        }
    };
    let mut packet = [0u64; 207];
    packet[0] = MAGIC;
    packet[1] = signo as u64;
    packet[2] = u64::from(offset);
    packet[3..107].copy_from_slice(&frame_words(&recovered));
    packet[107..].copy_from_slice(&native_words(&native));
    let result = unsafe {
        libc::write(
            OUTPUT.load(Ordering::Relaxed),
            packet.as_ptr().cast(),
            core::mem::size_of_val(&packet),
        )
    };
    unsafe {
        libc::_exit(if result == core::mem::size_of_val(&packet) as isize {
            0
        } else {
            95
        });
    }
}

#[test]
fn capture_child() {
    let Ok(case) = std::env::var("SHIM_RECOVERY_CASE") else {
        return;
    };
    let case: usize = case.parse().unwrap();
    let offset: isize = std::env::var("SHIM_RECOVERY_OFFSET")
        .unwrap()
        .parse()
        .unwrap();
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("SHIM_RECOVERY_FILE").unwrap())
        .unwrap();
    let artifact = Compiler::compile(source(case), target()).unwrap();
    let artifact = Arc::new(if offset >= 0 {
        artifact.with_trap(offset as usize)
    } else {
        artifact
    });
    let executable = Arena::new(65536).unwrap().publish(&artifact).unwrap();
    let mut state = initial(artifact.source().isa());
    // 与 Registration::execute 相同的入场契约：没有跳转表时使用空查找缓存。
    let bases = crate::runtime::native::LookupCache::empty();
    state.lookup = bases.lookup;
    state.return_cache = bases.return_cache;
    state.call_stack = crate::runtime::native::LookupCache::empty_call_stack();
    state.call_stack_top = 0;
    let mut memory = super::super::Bytes([0u8; 64]);
    if case >= 18 {
        memory[8..16].copy_from_slice(&LOADED.to_le_bytes());
        state.window_base = memory.as_mut_ptr() as u64;
        if state.isa() == Isa::A64 {
            state.gpr[if case == 24 { 18 } else { 1 }] = 8;
        } else {
            state.gpr[3] = 8;
        }
    }
    if case == 27 {
        state.sp = 8;
    }
    if case == 15 {
        state.sp = 0x0102_0304_1234_abf0;
    }
    if case == 16 {
        state.flags = 0x4000_0000;
    }
    if case == 3 {
        state.gpr[1] = 0;
    }
    ARTIFACT.store(Arc::as_ptr(&artifact).cast_mut(), Ordering::Relaxed);
    let state_pointer = std::ptr::addr_of_mut!(state);
    FRAME.store(state_pointer, Ordering::Relaxed);
    CODE.store(
        executable.mapping.execute.as_ptr() as u64 + executable.offset as u64,
        Ordering::Relaxed,
    );
    OUTPUT.store(output.as_raw_fd(), Ordering::Relaxed);
    // Generated A64 code runs with the hardware SP at window base + guest SP;
    // like the runtime dispatcher, this raw capture handler needs its own stack.
    let mut stack = vec![0u8; 256 * 1024];
    let alternate = libc::stack_t {
        ss_sp: stack.as_mut_ptr().cast(),
        ss_flags: 0,
        ss_size: stack.len(),
    };
    assert_eq!(
        unsafe { libc::sigaltstack(&alternate, std::ptr::null_mut()) },
        0
    );
    for signal in [libc::SIGTRAP, libc::SIGSEGV, libc::SIGBUS, libc::SIGILL] {
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_sigaction = capture as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        unsafe {
            libc::sigfillset(&mut action.sa_mask);
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    unsafe {
        asm::enter(
            state_pointer,
            executable.mapping.execute.as_ptr() as u64 + executable.offset as u64,
            false,
            std::ptr::null(),
            true,
        );
    }
    std::process::exit(3); // 此处表示注入点不可达，不算捕获通过。
}
