use super::{abi::*, *};
use crate::runtime::{files::FileResource, memory::AddressSpace};
use std::{mem, sync::atomic::AtomicU64};

const PAGE: u64 = SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET as u64;

const _: () = {
    assert!(PAGE == 4096);
    assert!(SYSTRAP_SYSCALL_THREAD_MESSAGE_SIZE == 2 * PAGE as i64);
    assert!(SYSCALL_SENTRY_MESSAGE_SIZE <= PAGE as usize);
    assert!(SYSCALL_STUB_MESSAGE_SIZE <= PAGE as usize);
    assert!(SYSCALL_SENTRY_MESSAGE_STATE_SIZE == mem::size_of::<AtomicU32>());
    assert!(SYSCALL_SENTRY_MESSAGE_STATE_ALIGN == mem::align_of::<AtomicU32>());
    assert!(SYSCALL_SENTRY_MESSAGE_SYSNO_SIZE == mem::size_of::<u64>());
    assert!(SYSCALL_SENTRY_MESSAGE_ARGS_SIZE == mem::size_of::<[u64; 6]>());
    assert!(SYSCALL_SENTRY_MESSAGE_ARGS_ARRAY_LEN == 6);
    assert!(SYSCALL_SENTRY_MESSAGE_ARGS_ELEMENT_SIZE == mem::size_of::<u64>());
    assert!(SYSCALL_STUB_MESSAGE_RET_SIZE == mem::size_of::<AtomicU64>());
    assert!(SYSCALL_STUB_MESSAGE_RET_ALIGN == mem::align_of::<AtomicU64>());
};

impl Message {
    /// 核对真实映射、来源、完整页覆盖和 ABI 尺寸。初始 state 必须为 0。
    ///
    /// # Safety
    /// 调用方必须保证直到本对象及其使用者全部销毁，这两页不被重映射、
    /// 改权限或解除映射，来源文件不缩短。Sentry 是 state/sysno/args 的唯一
    /// 写者，串行请求；一个服务线程是 ret 的唯一写者。不保留 payload 引用。
    pub unsafe fn new(
        space: &AddressSpace,
        address: u64,
        file: &FileResource,
        offset: u64,
    ) -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        let end = offset.checked_add(2 * PAGE).ok_or_else(invalid)?;
        if !address.is_multiple_of(PAGE) || !offset.is_multiple_of(PAGE) {
            return Err(invalid());
        }
        let stat = rustix::fs::fstat(file.file())?;
        if stat.st_size < 0 || (stat.st_size as u64) < end {
            return Err(invalid());
        }
        Self::page(space, address, file, offset, libc::PROT_READ)?;
        let reply_address = address.checked_add(PAGE).ok_or_else(invalid)?;
        Self::page(
            space,
            reply_address,
            file,
            offset + PAGE,
            libc::PROT_READ | libc::PROT_WRITE,
        )?;
        let request =
            NonNull::new(space.host_address(address, PAGE)? as *mut u8).ok_or_else(invalid)?;
        let reply = NonNull::new(space.host_address(reply_address, PAGE)? as *mut u8)
            .ok_or_else(invalid)?;
        if !(request.as_ptr().addr() + SYSCALL_SENTRY_MESSAGE_STATE_OFFSET)
            .is_multiple_of(SYSCALL_SENTRY_MESSAGE_STATE_ALIGN)
            || !(reply.as_ptr().addr() + SYSCALL_STUB_MESSAGE_RET_OFFSET)
                .is_multiple_of(SYSCALL_STUB_MESSAGE_RET_ALIGN)
        {
            return Err(invalid());
        }
        let view = Self {
            request,
            reply,
            delivered: AtomicU32::new(0),
        };
        if view.state().load(Ordering::Acquire) != 0 {
            return Err(invalid());
        }
        Ok(view)
    }

    fn page(
        space: &AddressSpace,
        address: u64,
        file: &FileResource,
        offset: u64,
        protection: i32,
    ) -> io::Result<()> {
        let end = address
            .checked_add(PAGE)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
        let mut next = address;
        while next < end {
            let entry = space
                .mapping(next)?
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
            if entry.protection != protection
                || entry.flags & (libc::MAP_SHARED | libc::MAP_PRIVATE) != libc::MAP_SHARED
                || entry.flags & libc::MAP_ANONYMOUS != 0
                || entry
                    .resource
                    .is_none_or(|actual| actual.identity() != file.identity())
                || entry.offset.checked_add(next - entry.range.start)
                    != offset.checked_add(next - address)
            {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            next = entry.range.end.min(end);
        }
        Ok(())
    }

    pub(super) fn state(&self) -> &AtomicU32 {
        unsafe {
            &*self
                .request
                .as_ptr()
                .add(SYSCALL_SENTRY_MESSAGE_STATE_OFFSET)
                .cast()
        }
    }

    pub(super) fn result(&self) -> &AtomicU64 {
        unsafe {
            &*self
                .reply
                .as_ptr()
                .add(SYSCALL_STUB_MESSAGE_RET_OFFSET)
                .cast()
        }
    }

    pub(super) unsafe fn request(&self) -> (u64, [u64; 6]) {
        // Acquire state 已经取得本次 payload；不创建跨进程可变内存的 Rust slice。
        let number = unsafe {
            self.request
                .as_ptr()
                .add(SYSCALL_SENTRY_MESSAGE_SYSNO_OFFSET)
                .cast::<u64>()
                .read_volatile()
        };
        let arguments = std::array::from_fn(|index| unsafe {
            self.request
                .as_ptr()
                .add(
                    SYSCALL_SENTRY_MESSAGE_ARGS_OFFSET
                        + index * SYSCALL_SENTRY_MESSAGE_ARGS_ELEMENT_SIZE,
                )
                .cast::<u64>()
                .read_volatile()
        });
        (number, arguments)
    }
}
