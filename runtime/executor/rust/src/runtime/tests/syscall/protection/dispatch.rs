use super::*;
use crate::runtime::memory::{AddressSpace, MappingError};

pub(super) struct Service<'a> {
    space: &'a mut AddressSpace,
    rejected: usize,
    mapped: usize,
    benign: usize,
}

impl<'a> Service<'a> {
    pub fn new(space: &'a mut AddressSpace) -> Self {
        Self {
            space,
            rejected: 0,
            mapped: 0,
            benign: 0,
        }
    }

    pub fn call(&mut self, number: u64, args: [u64; 6]) -> io::Result<i64> {
        if number == libc::SYS_getpid as u64 {
            assert_eq!(args, Request::benign().arguments);
            self.benign += 1;
            return Ok(i64::from(unsafe { libc::getpid() }));
        }
        // serve 已 acquire 序号并复制完 payload，对端等回复而不发布下一请求；
        // 这里没有 ret/state/payload 并发写，可以复制完整页后执行原生映射 API。
        let before = Snapshot::take(self.space);
        let result = match number as libc::c_long {
            libc::SYS_mmap => unsafe { self.space.map(args) }.map(|address| address as i64),
            libc::SYS_mprotect => unsafe {
                self.space
                    .protect(args[0], args[1], i32::try_from(args[2]).unwrap())
            }
            .map(|()| 0),
            libc::SYS_munmap => unsafe { self.space.unmap(args[0], args[1]) }.map(|()| 0),
            _ => panic!("unexpected test service syscall {number}"),
        };
        match result {
            Err(MappingError::System(error)) => {
                let errno = error.raw_os_error().expect("retain real mapping errno");
                assert_eq!(errno, libc::EBUSY, "syscall {number} {args:x?}");
                before.assert_unchanged(self.space);
                self.rejected += 1;
                // 用户输入错误是正常 Linux 回复，不能让 serve Err 悬挂 Sentry。
                Ok(-i64::from(errno))
            }
            Err(error @ MappingError::Unusable { .. }) => {
                panic!("protocol rejection must precede any native edit: {error}")
            }
            Ok(value) => {
                let ordinary = Request::guest_map();
                assert_eq!((number, args), (ordinary.number, ordinary.arguments));
                assert_eq!(value, GUEST as i64);
                let host = self.space.host_address(GUEST, ALIGN).unwrap();
                unsafe { (host as *mut u8).write_bytes(GUEST_BYTE, ALIGN as usize) };
                Snapshot::take(self.space);
                self.mapped += 1;
                Ok(value)
            }
        }
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (self.rejected, self.mapped, self.benign)
    }
}
