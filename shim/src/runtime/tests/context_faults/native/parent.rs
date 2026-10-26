//! 同线程同 VMA 的原生对照；真实故障后只调整 PC 到该短函数的 ret。

use super::*;
use std::{
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering},
};

static OUTPUT: AtomicI32 = AtomicI32::new(-1);
static EXPECTED_PC: AtomicU64 = AtomicU64::new(0);
static RESUME_PC: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static WRITTEN: AtomicI32 = AtomicI32::new(0);
const SIGNALS: [i32; 2] = [libc::SIGSEGV, libc::SIGBUS];

struct Disposition {
    original: [libc::sigaction; 2],
}

impl Disposition {
    fn install() -> io::Result<Self> {
        // SAFETY: Zeroed sigaction fields form writable query storage for libc.
        let mut original: [libc::sigaction; 2] = unsafe { core::mem::zeroed() };
        for (signal, action) in SIGNALS.into_iter().zip(&mut original) {
            // SAFETY: Query only; action is a complete writable sigaction.
            if unsafe { libc::sigaction(signal, std::ptr::null(), action) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if action.sa_flags & libc::SA_SIGINFO == 0 || action.sa_sigaction <= 1 {
                return Err(io::Error::other(format!(
                    "signal {signal}: expected registered SA_SIGINFO handler"
                )));
            }
        }
        let disposition = Self { original };
        for (signal, original) in SIGNALS.into_iter().zip(disposition.original) {
            let mut action = original;
            action.sa_sigaction = capture as *const () as usize;
            // SAFETY: Retain the registered flags/mask/restorer and use our live handler.
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(disposition)
    }
}

impl Drop for Disposition {
    fn drop(&mut self) {
        for (signal, action) in SIGNALS.into_iter().zip(&self.original) {
            // SAFETY: action is the saved disposition for this signal.
            if unsafe { libc::sigaction(signal, action, std::ptr::null_mut()) } != 0 {
                std::process::abort();
            }
        }
    }
}

unsafe extern "C" fn capture(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    // SAFETY: Kernel SA_SIGINFO parameters are live for this handler invocation.
    let packet = unsafe { snapshot(signal, info, raw) };
    // SAFETY: OUTPUT belongs to the active oracle; packet remains readable until write returns.
    let written = unsafe {
        libc::write(
            OUTPUT.load(Ordering::Relaxed),
            packet.as_ptr().cast(),
            packet.len(),
        )
    };
    WRITTEN.store(written as i32, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
    let pc = u64::from_ne_bytes(packet[32..40].try_into().unwrap());
    if pc != EXPECTED_PC.load(Ordering::Relaxed) {
        // SAFETY: Unexpected native PC terminates without unwinding through a signal frame.
        unsafe { libc::_exit(97) };
    }
    // SAFETY: The selected resume is the matching routine's ret. SP, LR and every
    // other machine register remain the real kernel snapshot.
    unsafe { (*raw.cast::<libc::ucontext_t>()).uc_mcontext.pc = RESUME_PC.load(Ordering::Relaxed) };
}

/// # Safety
/// The caller must keep the addressed mapping or reservation alive until return,
/// including all sixteen bytes for ComparePair, eight for Load/Store or one for byte accesses. Page
/// protection and truncated backing may intentionally fault. Any writable bytes
/// must be exclusively available for this access, without live Rust aliases.
/// No other oracle or guest execution may run while this call replaces the
/// process-wide signal dispositions and uses the shared capture slots.
pub(in crate::runtime::tests) unsafe fn reference(
    access: Access,
    address: *mut u8,
    value: u64,
) -> io::Result<Observation> {
    let mut pipe = [-1; 2];
    // SAFETY: pipe has the two writable FD slots required by pipe2.
    if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Successful pipe2 transferred distinct FDs to these sole owners.
    let (reader, writer) =
        unsafe { (OwnedFd::from_raw_fd(pipe[0]), OwnedFd::from_raw_fd(pipe[1])) };
    OUTPUT.store(writer.as_raw_fd(), Ordering::Relaxed);
    EXPECTED_PC.store(access.site(), Ordering::Relaxed);
    RESUME_PC.store(access.resume(), Ordering::Relaxed);
    CALLS.store(0, Ordering::Relaxed);
    WRITTEN.store(0, Ordering::Relaxed);
    let disposition = Disposition::install()?;
    // SAFETY: Caller supplied an owned mapped/protected address; capture is installed.
    unsafe { access.enter(address, value) };
    drop(disposition);
    drop(writer);
    if CALLS.load(Ordering::Relaxed) != 1 || WRITTEN.load(Ordering::Relaxed) != PACKET_BYTES as i32
    {
        return Err(io::Error::other(format!(
            "parent native access={access:?} calls={}, written={}",
            CALLS.load(Ordering::Relaxed),
            WRITTEN.load(Ordering::Relaxed)
        )));
    }
    let mut bytes = [0; PACKET_BYTES];
    std::fs::File::from(reader).read_exact(&mut bytes)?;
    decode(bytes, access)
}
