//! systrap 宿主 syscall 请求页的 Rust 执行端。

use core::{
    ffi::c_void,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

use crate::{
    cbinding::sysmsg as abi,
    error::Error,
    fd_courier, guest_memory, rt,
    sys::raw_syscall,
    systrap::{futex_wait, futex_wake},
};

pub struct SyscallExecutor {
    request: NonNull<abi::syscall_sentry_message>,
    response: NonNull<abi::syscall_stub_message>,
    guest_lo: u64,
    guest_hi: u64,
    courier_fd: i32,
}

// SAFETY: the sentry owns request writes; this executor is the only response
// writer. The state futex is the publication barrier for both pages.
unsafe impl Send for SyscallExecutor {}

const _: () = {
    assert!(core::mem::size_of::<abi::syscall_sentry_message>() == 64);
    assert!(core::mem::size_of::<abi::syscall_stub_message>() == 8);
};

impl SyscallExecutor {
    /// # Safety
    /// request and response refer to distinct shared pages valid until serve returns.
    /// The sentry must not publish its first request until serve is ready.
    pub unsafe fn new(
        request: *mut c_void,
        response: *mut c_void,
        guest_lo: u64,
        guest_hi: u64,
        courier_fd: i32,
    ) -> Option<Self> {
        if guest_lo >= guest_hi || guest_lo & 4095 != 0 || guest_hi & 4095 != 0 {
            return None;
        }
        let request = NonNull::new(request.cast::<abi::syscall_sentry_message>())?;
        let response = NonNull::new(response.cast::<abi::syscall_stub_message>())?;
        let state =
            unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*request.as_ptr()).state)) };
        if state.load(Ordering::Acquire) != 0 {
            return None;
        }
        Some(Self {
            request,
            response,
            guest_lo,
            guest_hi,
            courier_fd,
        })
    }

    fn in_window(&self, addr: u64, len: u64) -> bool {
        addr >= self.guest_lo
            && len != 0
            && addr
                .checked_add(len)
                .is_some_and(|end| end <= self.guest_hi)
    }

    fn sync_code_range(&self, host_addr: u64, len: u64, prot: u64) {
        // mmap(MAP_FIXED), mprotect and munmap are serialized by the single
        // syscallThread. Gum invalidation runs here, never on a followed
        // guest thread. A failed update leaves address and code views out of
        // sync, so this worker must exit instead of reporting syscall success.
        if !rt::unregister_code(host_addr, len)
            || (prot & libc::PROT_EXEC as u64 != 0 && !rt::register_code(host_addr, len))
        {
            unsafe { libc::_exit(125) };
        }
    }

    fn execute(&self, sysno: u64, mut args: [u64; 6]) -> i64 {
        match sysno as i64 {
            libc::SYS_mmap => {
                if !self.in_window(args[0], args[1]) || args[3] & libc::MAP_FIXED as u64 == 0 {
                    return -(libc::EPERM as i64);
                }
                let logical = args[0];
                let Some(host) = guest_memory::host_address(logical, args[1]) else {
                    return -(libc::EPERM as i64);
                };
                args[0] = host;
                if args[3] & libc::MAP_ANONYMOUS as u64 == 0 {
                    if self.courier_fd < 0 {
                        return -(libc::ENOTCONN as i64);
                    }
                    let fd = match fd_courier::recv_one_fd(self.courier_fd) {
                        Ok(fd) => fd,
                        Err(errno) => return -(errno as i64),
                    };
                    args[4] = fd as u64;
                    let result = raw_syscall(sysno, args);
                    log::info!("diag.mmap logical={:#x} host={:#x} len={:#x} => {:#x}", logical, host, args[1], result);
                    let _ = raw_syscall(libc::SYS_close as u64, [fd as u64, 0, 0, 0, 0, 0]);
                    if result == host as i64 {
                        self.sync_code_range(host, args[1], args[2]);
                        return logical as i64;
                    }
                    return result;
                }
                let result = raw_syscall(sysno, args);
                if result == host as i64 {
                    self.sync_code_range(host, args[1], args[2]);
                    return logical as i64;
                }
                result
            }
            libc::SYS_munmap => {
                if !self.in_window(args[0], args[1]) {
                    return -(libc::EPERM as i64);
                }
                let Some(host) = guest_memory::host_address(args[0], args[1]) else {
                    return -(libc::EPERM as i64);
                };
                log::info!("diag.munmap logical={:#x} len={:#x}", args[0], args[1]);
                let result = guest_memory::unmap_guest(args[0], args[1]);
                if result == 0 {
                    self.sync_code_range(host, args[1], 0);
                }
                result
            }
            libc::SYS_mprotect => {
                if !self.in_window(args[0], args[1]) {
                    return -(libc::EPERM as i64);
                }
                let Some(host) = guest_memory::host_address(args[0], args[1]) else {
                    return -(libc::EPERM as i64);
                };
                args[0] = host;
                let result = raw_syscall(sysno, args);
                if result == 0 {
                    self.sync_code_range(host, args[1], args[2]);
                }
                result
            }
            _ => -(libc::ENOSYS as i64),
        }
    }

    /// 执行原版 syscallThread 的锁步请求，直到收到停止标志。
    pub fn serve(&self, stop: &AtomicBool) -> Result<(), Error> {
        let req = self.request.as_ptr();
        let state = unsafe { AtomicU32::from_ptr(core::ptr::addr_of_mut!((*req).state)) };
        let mut expected = 1u32;
        while !stop.load(Ordering::Acquire) {
            let current = state.load(Ordering::Acquire);
            if current != expected {
                if current > expected {
                    return Err(Error::Queue("systrap syscall 请求序号跳跃"));
                }
                let _ = futex_wait(state.as_ptr(), current);
                continue;
            }
            let sysno = unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*req).sysno)) };
            let args = unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*req).args)) };
            let ret = self.execute(sysno, args);
            unsafe {
                core::sync::atomic::AtomicU64::from_ptr(core::ptr::addr_of_mut!(
                    (*self.response.as_ptr()).ret
                ))
            }
            .store(ret as u64, Ordering::Release);
            // Publish the next expected sequence before waking sentry. Once
            // FUTEX_WAKE succeeds, sentry may immediately post another call.
            expected = expected.wrapping_add(1);
            // The original systrap protocol does not change state for the
            // response. Wake until the sentry has entered FUTEX_WAIT.
            while !stop.load(Ordering::Acquire) {
                let woke = futex_wake(state.as_ptr());
                if woke > 0 {
                    break;
                }
                if woke < 0 {
                    return Err(Error::Io {
                        reason: "systrap syscall FUTEX_WAKE 失败",
                        errno: (-woke) as i32,
                    });
                }
                std::thread::yield_now();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread};

    #[test]
    fn syscall_message_handoff() {
        let (_, limit) = guest_memory::bounds().unwrap();
        let logical = 0x10000;
        let host = guest_memory::host_address(logical, 4096).unwrap();
        let page = unsafe {
            libc::mmap(
                host as *mut c_void,
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        assert_eq!(page as u64, host);
        let mut req: Box<abi::syscall_sentry_message> = Box::new(unsafe { core::mem::zeroed() });
        let mut resp: Box<abi::syscall_stub_message> = Box::new(unsafe { core::mem::zeroed() });
        resp.ret = u64::MAX;
        let executor = unsafe {
            SyscallExecutor::new(
                (&mut *req as *mut abi::syscall_sentry_message).cast(),
                (&mut *resp as *mut abi::syscall_stub_message).cast(),
                0,
                limit,
                -1,
            )
            .unwrap()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || executor.serve(&stop).unwrap())
        };
        req.sysno = libc::SYS_mprotect as u64;
        req.args = [
            logical,
            4096,
            (libc::PROT_READ | libc::PROT_WRITE) as u64,
            0,
            0,
            0,
        ];
        let state = unsafe { AtomicU32::from_ptr(&mut req.state) };
        state.store(1, Ordering::Release);
        let _ = futex_wake(state.as_ptr());
        // A response is complete only after a wake, not merely after reading
        // the response word, since the worker retries the wake until observed.
        while futex_wait(state.as_ptr(), 1) != 0 {}
        assert_eq!(
            unsafe { core::sync::atomic::AtomicU64::from_ptr(&mut resp.ret) }
                .load(Ordering::Acquire) as i64,
            0
        );
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        assert_eq!(guest_memory::unmap_guest(logical, 4096), 0);
    }
}
