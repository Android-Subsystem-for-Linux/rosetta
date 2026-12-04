use super::*;

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::control_mask::{name}"))
    }

    pub fn pipe(nonblocking: bool) -> (OwnedFd, OwnedFd) {
        let mut descriptors = [-1; 2];
        let flags = libc::O_CLOEXEC | if nonblocking { libc::O_NONBLOCK } else { 0 };
        assert_eq!(unsafe { libc::pipe2(descriptors.as_mut_ptr(), flags) }, 0);
        unsafe {
            (
                OwnedFd::from_raw_fd(descriptors[0]),
                OwnedFd::from_raw_fd(descriptors[1]),
            )
        }
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }
}

pub(super) struct Fixture;
