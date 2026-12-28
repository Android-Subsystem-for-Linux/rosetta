use crate::runtime::{
    files::Table,
    memory::{AddressSpace, Reservation},
};
use std::{
    os::{
        fd::{AsFd, OwnedFd},
        unix::process::ExitStatusExt,
    },
    process::Command,
    sync::Arc,
    time::Duration,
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
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            &format!("runtime::tests::source_compare::{test}"),
            "--test-threads=1",
            "--nocapture",
        ])
        .env("SHIM_SOURCE_COMPARE_CHILD", &marker);
    let output = crate::runtime::tests::run_child_with_timeout(
        command,
        &format!("source comparison child {test}/{case}"),
        Duration::from_secs(20),
    );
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
    crate::runtime::tests::isolated_complete()
}

pub(super) struct SyncMask {
    _guard: crate::runtime::tests::SigMaskGuard,
}

impl SyncMask {
    pub(super) fn new(blocked: bool) -> Self {
        let action = if blocked {
            libc::SIG_BLOCK
        } else {
            libc::SIG_UNBLOCK
        };
        Self {
            _guard: crate::runtime::tests::SigMaskGuard::apply(
                action,
                [
                    libc::SIGSEGV,
                    libc::SIGBUS,
                    libc::SIGILL,
                    libc::SIGFPE,
                    libc::SIGTRAP,
                ],
            ),
        }
    }
}

pub(super) fn pattern(offset: usize, length: usize) -> Vec<u8> {
    (offset..offset + length)
        .map(|index| (index.wrapping_mul(37).wrapping_add(0x43) & 255) as u8)
        .collect()
}

pub(super) fn errno_checked<T>(action: impl FnOnce() -> T) -> T {
    let address = crate::runtime::tests::support::errno_ptr();
    // SAFETY: `address` points to the current thread's errno slot.
    unsafe {
        *address = libc::E2BIG;
    }
    let result = action();
    // SAFETY: `address` remains valid for the current thread's errno slot.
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
        let mut view = Reservation::new(rustix::param::page_size()).unwrap();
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
        AddressSpace::new(8 * 4096, 1 << 47..(1 << 47) + 4 * 4096, table).unwrap()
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
                (libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) as u64,
                flags as u64,
                10,
                0,
            ])
        }
        .unwrap();
    }
}
