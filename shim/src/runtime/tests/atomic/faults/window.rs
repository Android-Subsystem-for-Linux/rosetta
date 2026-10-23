use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub(super) struct Window {
    pointer: *mut libc::c_void,
    page: usize,
    owned_len: usize,
    kind: u32,
    offset: u64,
    backing: Option<OwnedFd>,
}

impl Window {
    pub fn new(kind: u32) -> Self {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let backing = if kind == 2 {
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_memfd_create,
                    c"shim-cas-eof".as_ptr(),
                    libc::MFD_CLOEXEC,
                )
            };
            assert!(fd >= 0);
            let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
            assert_eq!(
                unsafe { libc::ftruncate(fd.as_raw_fd(), (page * 2) as libc::off_t) },
                0
            );
            Some(fd)
        } else {
            None
        };
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page * 2,
                libc::PROT_READ | libc::PROT_WRITE,
                if backing.is_some() {
                    libc::MAP_SHARED
                } else {
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS
                },
                backing.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                0,
            )
        };
        assert_ne!(pointer, libc::MAP_FAILED);
        unsafe { std::ptr::write_bytes(pointer.cast::<u8>(), 0x87, page * 2) };
        Self {
            pointer,
            page,
            owned_len: page * 2,
            kind,
            offset: page as u64 + u64::from(kind == 3),
            backing,
        }
    }
    pub fn arm(&mut self) {
        let second = unsafe { self.pointer.cast::<u8>().add(self.page).cast() };
        match self.kind {
            0 => {
                assert_eq!(unsafe { libc::munmap(second, self.page) }, 0);
                self.owned_len = self.page;
            }
            1 => assert_eq!(
                unsafe { libc::mprotect(second, self.page, libc::PROT_READ) },
                0
            ),
            2 => assert_eq!(
                unsafe {
                    libc::ftruncate(
                        self.backing.as_ref().unwrap().as_raw_fd(),
                        self.page as libc::off_t,
                    )
                },
                0
            ),
            3 => {}
            _ => unreachable!("CAS fault kind"),
        }
    }
    pub fn base(&self) -> u64 {
        self.pointer as u64
    }
    pub fn offset(&self) -> u64 {
        self.offset
    }
    pub fn value() -> u64 {
        0x8787_8787_8787_8787
    }
    pub fn prefix(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.pointer.cast(), self.page) }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        assert_eq!(unsafe { libc::munmap(self.pointer, self.owned_len) }, 0);
    }
}
