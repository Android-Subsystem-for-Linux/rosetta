use super::*;

pub(super) struct Pipe {
    pub read: OwnedFd,
    pub write: OwnedFd,
}

impl Pipe {
    pub fn new(flags: i32) -> Self {
        let mut fds = [-1; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), flags) }, 0);
        Self {
            read: unsafe { OwnedFd::from_raw_fd(fds[0]) },
            write: unsafe { OwnedFd::from_raw_fd(fds[1]) },
        }
    }

    pub fn ordinary() -> Self {
        Self::new(libc::O_NONBLOCK | libc::O_CLOEXEC)
    }

    pub fn capacity(&self) -> usize {
        let capacity = unsafe { libc::fcntl(self.read.as_raw_fd(), libc::F_GETPIPE_SZ) };
        assert!(capacity > 0, "{:?}", io::Error::last_os_error());
        capacity as usize
    }

    pub fn resize(&self, capacity: i32) {
        let actual = unsafe { libc::fcntl(self.read.as_raw_fd(), libc::F_SETPIPE_SZ, capacity) };
        assert!(actual >= capacity, "{:?}", io::Error::last_os_error());
        assert_eq!(self.capacity(), actual as usize);
    }

    pub fn owner(fd: i32, kind: u32, pid: i32, signal: i32) {
        let mut owner = uapi::f_owner_ex { type_: -1, pid: -1 };
        assert_eq!(
            unsafe { libc::fcntl(fd, uapi::F_GETOWN_EX as i32, &mut owner) },
            0
        );
        assert_eq!((owner.type_, owner.pid), (kind as i32, pid));
        assert_eq!(unsafe { libc::fcntl(fd, uapi::F_GETSIG as i32) }, signal);
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(flags >= 0);
        assert_ne!(flags & libc::O_ASYNC, 0);
        assert_ne!(flags & libc::O_NONBLOCK, 0);
        assert_ne!(
            unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }

    pub fn write(fd: &OwnedFd, bytes: &[u8]) {
        assert_eq!(rustix::io::write(fd, bytes).unwrap(), bytes.len());
    }
}

pub(super) struct Mask(libc::sigset_t);

impl Mask {
    pub fn block() -> Self {
        let mut set = unsafe { std::mem::zeroed() };
        let mut previous = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::sigemptyset(&mut set), 0);
            assert_eq!(libc::sigaddset(&mut set, libc::SIGCHLD), 0);
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous),
                0
            );
        }
        Self(previous)
    }

    pub fn unblock() {
        let mut set = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::sigemptyset(&mut set), 0);
            assert_eq!(libc::sigaddset(&mut set, libc::SIGCHLD), 0);
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()),
                0
            );
        }
    }
}

impl Drop for Mask {
    fn drop(&mut self) {
        assert_eq!(
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) },
            0
        );
    }
}
