use crate::runtime::{
    files::Table,
    memory::{AddressSpace, Reservation},
};
use std::{
    os::{
        fd::{AsFd, OwnedFd},
        unix::process::ExitStatusExt,
    },
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) enum Outcome {
    Code(i32),
    Signal(i32),
}

pub(super) fn child(test: &str, case: &str, expected: Outcome) -> bool {
    let marker = format!("{test}:{case}");
    if let Ok(current) = std::env::var("SHIM_SOURCE_COMPARE_CHILD") {
        return current != marker;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("runtime::tests::source_compare::{test}"),
            "--test-threads=1",
            "--nocapture",
        ])
        .env("SHIM_SOURCE_COMPARE_CHILD", marker)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            panic!(
                "source comparison child timed out: {test}/{case}: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let output = child.wait_with_output().unwrap();
    let matched = match expected {
        Outcome::Code(code) => output.status.code() == Some(code),
        Outcome::Signal(signal) => output.status.signal() == Some(signal),
    };
    assert!(
        matched,
        "{test}/{case}: {:?}; {} {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    true
}

pub(super) fn complete() -> ! {
    unsafe { libc::_exit(73) }
}

pub(super) struct SyncMask(libc::sigset_t);

impl SyncMask {
    pub(super) fn new(blocked: bool) -> Self {
        let mut set = unsafe { std::mem::zeroed() };
        let mut previous = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigemptyset(&mut set);
            for signal in [
                libc::SIGSEGV,
                libc::SIGBUS,
                libc::SIGILL,
                libc::SIGFPE,
                libc::SIGTRAP,
            ] {
                libc::sigaddset(&mut set, signal);
            }
            assert_eq!(
                libc::pthread_sigmask(
                    if blocked {
                        libc::SIG_BLOCK
                    } else {
                        libc::SIG_UNBLOCK
                    },
                    &set,
                    &mut previous
                ),
                0
            );
        }
        Self(previous)
    }
}

impl Drop for SyncMask {
    fn drop(&mut self) {
        assert_eq!(
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) },
            0
        );
    }
}

pub(super) fn pattern(offset: usize, length: usize) -> Vec<u8> {
    (offset..offset + length)
        .map(|index| (index.wrapping_mul(37).wrapping_add(0x43) & 255) as u8)
        .collect()
}

pub(super) fn errno_checked(action: impl FnOnce() -> bool) -> bool {
    #[cfg(target_os = "android")]
    let address = unsafe { libc::__errno() };
    #[cfg(target_os = "linux")]
    let address = unsafe { libc::__errno_location() };
    unsafe {
        *address = libc::E2BIG;
    }
    let result = action();
    let after = unsafe { *address };
    assert_eq!(after, libc::E2BIG);
    result
}

pub(super) struct Memory {
    pub(super) fd: OwnedFd,
    view: Reservation,
}

impl Memory {
    pub(super) fn new() -> Self {
        let fd = rustix::fs::memfd_create(c"shim-source-compare", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let mut view = Reservation::new(4096).unwrap();
        rustix::fs::ftruncate(&fd, view.capacity() as u64).unwrap();
        unsafe {
            view.replace(
                0,
                view.capacity(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_FIXED | libc::MAP_SHARED,
                Some(fd.as_fd()),
                0,
            )
        }
        .unwrap();
        let bytes = pattern(0, view.capacity());
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), view.base() as *mut u8, bytes.len());
        }
        Self { fd, view }
    }
    pub(super) fn base(&self) -> u64 {
        self.view.base()
    }
    pub(super) fn page(&self) -> usize {
        self.view.page_size()
    }
    pub(super) fn end(&self) -> u64 {
        self.base() + self.view.capacity() as u64
    }
    pub(super) fn store(&self, offset: usize, byte: u8) {
        assert!(offset < self.view.capacity());
        unsafe {
            ((self.base() + offset as u64) as *mut u8).write_volatile(byte);
        }
    }
    pub(super) fn space(&self) -> AddressSpace {
        let file = rustix::io::fcntl_dupfd_cloexec(&self.fd, 0).unwrap();
        let table = Arc::new(Table::seeded(10, 1, Arc::new(file)).unwrap());
        AddressSpace::new(6 * 4096, 1 << 47..(1 << 47) + 8192, table).unwrap()
    }
    pub(super) fn map(&self, space: &mut AddressSpace, pc: u64, shared: bool) {
        let flags = libc::MAP_FIXED
            | if shared {
                libc::MAP_SHARED
            } else {
                libc::MAP_PRIVATE
            };
        unsafe {
            space.map([
                pc,
                4096,
                (libc::PROT_READ | libc::PROT_WRITE) as u64,
                flags as u64,
                10,
                0,
            ])
        }
        .unwrap();
    }
}
