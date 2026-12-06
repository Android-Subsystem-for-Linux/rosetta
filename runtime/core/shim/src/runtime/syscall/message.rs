use super::{abi::*, *};
use crate::runtime::memory::AddressSpace;
use std::{mem, sync::atomic::AtomicU64};

const PAGE: u64 = SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET as u64;

// 两页都按页对齐映射，字段对齐只取决于页内偏移。
const _: () = {
    assert!(PAGE == 4096);
    assert!(SYSCALL_SENTRY_MESSAGE_STATE_OFFSET.is_multiple_of(SYSCALL_SENTRY_MESSAGE_STATE_ALIGN));
    assert!(SYSCALL_STUB_MESSAGE_RET_OFFSET.is_multiple_of(SYSCALL_STUB_MESSAGE_RET_ALIGN));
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
    /// 把资源表中 `file` 自 `offset` 起的两页以 R 与 RW 共享映射到 `address`，
    /// 并固定到地址空间退役。初始 state 必须为 0。
    ///
    /// # Safety
    /// 本对象及其使用者先于 `space` 销毁，来源文件不缩短。Sentry 是
    /// state/sysno/args 的唯一写者，串行请求；一个服务线程是 ret 的唯一写者。
    /// 不保留 payload 引用。
    pub unsafe fn new(
        space: &mut AddressSpace,
        address: u64,
        file: u64,
        offset: u64,
    ) -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        let reply_address = address.checked_add(PAGE).ok_or_else(invalid)?;
        let end = reply_address.checked_add(PAGE).ok_or_else(invalid)?;
        let reply_offset = offset.checked_add(PAGE).ok_or_else(invalid)?;
        let mut page = |start: u64, protection: i32, offset: u64| {
            // SAFETY: 映射先于任何执行和视图使用这两页；失败时调用方放弃整个地址空间。
            unsafe {
                space.map([
                    start,
                    PAGE,
                    protection as u64,
                    (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                    file,
                    offset,
                ])
            }
            .map_err(io::Error::other)?;
            NonNull::new(space.host_address(start, PAGE)? as *mut u8).ok_or_else(invalid)
        };
        let view = Self {
            request: page(address, libc::PROT_READ, offset)?,
            reply: page(
                reply_address,
                libc::PROT_READ | libc::PROT_WRITE,
                reply_offset,
            )?,
            delivered: AtomicU32::new(0),
        };
        if view.state().load(Ordering::Acquire) != 0 {
            return Err(invalid());
        }
        space.pin_protocol(&[address..reply_address, reply_address..end])?;
        Ok(view)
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
