//! 同进程、同线程原生对照：仅越过真实故障指令，由其 ret 正常返回。

use super::*;
use std::{
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering},
};

static OUTPUT: AtomicI32 = AtomicI32::new(-1);
static EXPECTED_PC: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static WRITTEN: AtomicI32 = AtomicI32::new(0);

struct Disposition {
    original: libc::sigaction,
}

impl Disposition {
    fn install() -> io::Result<Self> {
        let mut original: libc::sigaction = unsafe { core::mem::zeroed() };
        if unsafe { libc::sigaction(libc::SIGSEGV, std::ptr::null(), &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if original.sa_flags & libc::SA_SIGINFO == 0 || original.sa_sigaction <= 1 {
            return Err(io::Error::other("expected registered SA_SIGINFO handler"));
        }
        let mut action = original;
        action.sa_sigaction = capture as *const () as usize;
        // 与 DBT 相同的 flags、mask 和 restorer，包括 SA_ONSTACK。
        if unsafe { libc::sigaction(libc::SIGSEGV, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { original })
    }
}

impl Drop for Disposition {
    fn drop(&mut self) {
        // 不能让失败的测试留下进程级信号处置，影响其余测试。
        if unsafe { libc::sigaction(libc::SIGSEGV, &self.original, std::ptr::null_mut()) } != 0 {
            std::process::abort();
        }
    }
}

unsafe extern "C" fn capture(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    let packet = unsafe { snapshot(signal, info, raw) };
    let size = core::mem::size_of_val(&packet);
    let written =
        unsafe { libc::write(OUTPUT.load(Ordering::Relaxed), packet.as_ptr().cast(), size) };
    WRITTEN.store(written as i32, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
    if packet[4] != EXPECTED_PC.load(Ordering::Relaxed) {
        unsafe { libc::_exit(97) };
    }
    // site+4 就是该独立原生函数的 ret。保持真实 SP/X30 和其余现场，
    // 由 sigreturn 与 ret 正常回到原 Rust caller，不使用非局部跳转。
    unsafe { (*raw.cast::<libc::ucontext_t>()).uc_mcontext.pc = packet[4] + 4 };
}

pub(in crate::runtime::tests) fn reference(
    store: bool,
    address: *mut u8,
    value: u64,
) -> io::Result<Observation> {
    let mut pipe = [-1; 2];
    if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let reader = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
    let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
    OUTPUT.store(writer.as_raw_fd(), Ordering::Relaxed);
    EXPECTED_PC.store(expected_pc(store), Ordering::Relaxed);
    CALLS.store(0, Ordering::Relaxed);
    WRITTEN.store(0, Ordering::Relaxed);
    let disposition = Disposition::install()?;
    unsafe { enter(store, address, value) };
    drop(disposition);
    drop(writer);
    if CALLS.load(Ordering::Relaxed) != 1 || WRITTEN.load(Ordering::Relaxed) != 64 {
        return Err(io::Error::other(format!(
            "parent native calls={}, written={}",
            CALLS.load(Ordering::Relaxed),
            WRITTEN.load(Ordering::Relaxed)
        )));
    }
    let mut bytes = [0; 64];
    std::fs::File::from(reader).read_exact(&mut bytes)?;
    decode(bytes, store)
}
