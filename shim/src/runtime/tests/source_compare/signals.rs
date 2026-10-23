//! 精确 source-load PC 的故障归属；每种旧处置在独立子进程内安装。
use super::*;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};

static SIGNAL: AtomicI32 = AtomicI32::new(0);
static ADDRESS: AtomicU64 = AtomicU64::new(0);
static USER: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    fn shim_source_load16();
    fn shim_source_load8();
}

fn install(signal: i32, handler: usize, masked: &[i32]) {
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler;
    action.sa_flags = if handler == libc::SIG_DFL {
        0
    } else {
        libc::SA_SIGINFO
    };
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        for blocked in masked {
            libc::sigaddset(&mut action.sa_mask, *blocked);
        }
        assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
    }
}

unsafe extern "C" fn rejected(_: i32, _: *mut libc::siginfo_t, _: *mut libc::c_void) {
    unsafe { libc::_exit(89) };
}

pub(super) fn reject_forwarded_faults() {
    for signal in [libc::SIGSEGV, libc::SIGBUS] {
        install(signal, rejected as *const () as usize, &[]);
    }
}

unsafe extern "C" fn previous(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    let code = unsafe { (*info).si_code };
    if signal == SIGNAL.load(Ordering::Relaxed) {
        if USER.load(Ordering::Relaxed) {
            let pc = unsafe { (*raw.cast::<libc::ucontext_t>()).uc_mcontext.pc };
            if code == libc::SI_TKILL && pc == ADDRESS.load(Ordering::Relaxed) {
                CALLS.fetch_add(1, Ordering::Relaxed);
                return;
            }
        } else if code > 0 && unsafe { (*info).si_addr() as u64 } == ADDRESS.load(Ordering::Relaxed)
        {
            unsafe { libc::_exit(85) };
        }
    }
    unsafe { libc::_exit(86) };
}

unsafe extern "C" fn queue_at_source(_: i32, _: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    // 此 handler 的 mask 先扣住用户信号；sigreturn 恢复源码 load 的 PC
    // 和放行 mask 时，内核才在这个精确 PC 递送 SI_TKILL。
    if unsafe { libc::raise(SIGNAL.load(Ordering::Relaxed)) } != 0 {
        unsafe { libc::_exit(87) };
    }
    unsafe { (*raw.cast::<libc::ucontext_t>()).uc_mcontext.pc = ADDRESS.load(Ordering::Relaxed) };
}

#[unsafe(naked)]
unsafe extern "C" fn enter_at_source(_: u64, _: *const u8, _: usize) -> i32 {
    // C ABI 参数和原 LR 由 sigreturn 原样保留，再进入真实比较叶函数。
    core::arch::naked_asm!("brk #0x64", "ret");
}

#[test]
fn only_actual_source_faults_fix_up_and_other_signals_keep_their_chain() {
    let test = "signals::only_actual_source_faults_fix_up_and_other_signals_keep_their_chain";
    for case in [
        "snapshot16",
        "snapshot8",
        "snapshot4",
        "snapshot1",
        "host",
        "default",
        "user-segv",
        "user-bus",
        "user8-segv",
        "user8-bus",
    ] {
        let expected = if case == "default" {
            Outcome::Signal(libc::SIGSEGV)
        } else {
            Outcome::Code(85)
        };
        if child(test, case, expected) {
            continue;
        }
        let _mask = SyncMask::new(false);
        let memory = Memory::new();
        SIGNAL.store(
            if case.ends_with("-bus") {
                libc::SIGBUS
            } else {
                libc::SIGSEGV
            },
            Ordering::Relaxed,
        );
        let user = case.starts_with("user-") || case.starts_with("user8-");
        let width = if case.starts_with("user8-") { 8 } else { 16 };
        let address = if !user {
            memory.end()
        } else if width == 8 {
            shim_source_load8 as *const () as u64
        } else {
            shim_source_load16 as *const () as u64
        };
        ADDRESS.store(address, Ordering::Relaxed);
        USER.store(user, Ordering::Relaxed);
        install(
            SIGNAL.load(Ordering::Relaxed),
            if case == "default" {
                libc::SIG_DFL
            } else {
                previous as *const () as usize
            },
            &[],
        );
        if USER.load(Ordering::Relaxed) {
            install(
                libc::SIGTRAP,
                queue_at_source as *const () as usize,
                &[libc::SIGSEGV, libc::SIGBUS],
            );
        }
        let _execution = ExecutionThread::new().unwrap();
        if USER.load(Ordering::Relaxed) {
            let snapshot = pattern(0, width);
            assert_eq!(
                unsafe { enter_at_source(memory.base(), snapshot.as_ptr(), snapshot.len()) },
                0
            );
            assert_eq!(CALLS.load(Ordering::Relaxed), 1);
            unsafe { libc::_exit(85) };
        }
        if let Some(length) = case.strip_prefix("snapshot") {
            // 原始 C 指针刻意无效；不构造违反 Rust 引用契约的 &[u8]。
            unsafe {
                asm::shim_source_compare(
                    memory.base() as *const u8,
                    memory.end() as *const u8,
                    length.parse().unwrap(),
                );
            }
        } else {
            unsafe {
                core::arch::asm!("ldr {value}, [{address}]", value = out(reg) _, address = in(reg) memory.end(), options(nostack));
            }
        }
        panic!("non-source fault was swallowed: {case}");
    }
}
