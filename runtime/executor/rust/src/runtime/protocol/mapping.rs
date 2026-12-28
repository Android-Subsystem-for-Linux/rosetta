//! 双页映射控制通道：Page 0 RO (`MappingRequest`) + Page 1 RW (`MappingReply`)。

use crate::runtime::{RunControl, abi::*, futex, memory::AddressSpace};
use std::{
    io, mem,
    ptr::NonNull,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

const _: () = {
    assert!(GUEST_PAGE_SIZE == 4096);
    assert!(PROTOCOL_ALIGN == 16384);
    assert!(MAPPING_REQUEST_SIZE <= PROTOCOL_ALIGN as usize);
    assert!(MAPPING_REPLY_SIZE <= PROTOCOL_ALIGN as usize);
    assert!(MAPPING_REQUEST_REQ_SEQ_SIZE == mem::size_of::<AtomicU32>());
    assert!(MAPPING_REQUEST_REQ_SEQ_ALIGN == mem::align_of::<AtomicU32>());
    assert!(MAPPING_REQUEST_SYSNO_SIZE == mem::size_of::<u64>());
    assert!(MAPPING_REQUEST_ARGS_SIZE == mem::size_of::<[u64; 6]>());
    assert!(MAPPING_REQUEST_ARGS_ARRAY_LEN == 6);
    assert!(MAPPING_REQUEST_ARGS_ELEMENT_SIZE == mem::size_of::<u64>());
    assert!(MAPPING_REPLY_ACK_SEQ_SIZE == mem::size_of::<AtomicU32>());
    assert!(MAPPING_REPLY_ACK_SEQ_ALIGN == mem::align_of::<AtomicU32>());
    assert!(MAPPING_REPLY_RET_SIZE == mem::size_of::<AtomicU64>());
    assert!(MAPPING_REPLY_RET_ALIGN == mem::align_of::<AtomicU64>());
};

pub struct MappingChannel {
    request: NonNull<u8>,
    reply: NonNull<u8>,
}

// SAFETY: 共享协议页在 AddressSpace 存续期间固定；仅一条服务线程调用 `serve`，
// 关闭线程仅对 `req_seq` 调用 `FUTEX_WAKE`。
unsafe impl Send for MappingChannel {}
unsafe impl Sync for MappingChannel {}

impl MappingChannel {
    pub(super) fn from_raw(request: NonNull<u8>, reply: NonNull<u8>) -> Self {
        Self { request, reply }
    }

    /// 独立映射 2 个协议槽（Slot 0 RO + Slot 1 RW，各 `PROTOCOL_ALIGN` = 16 KiB）并固定到地址空间退役；
    /// 供单测与独立设备 peer 使用。
    ///
    /// # Safety
    /// 调用方保证本视图及其使用者先于 `space` 销毁，且来源文件在存续期间不缩短。
    pub unsafe fn new(
        space: &mut AddressSpace,
        address: u64,
        file: u64,
        offset: u64,
    ) -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        if !address.is_multiple_of(PROTOCOL_ALIGN) || !offset.is_multiple_of(PROTOCOL_ALIGN) {
            return Err(invalid());
        }
        let reply_addr = address.checked_add(PROTOCOL_ALIGN).ok_or_else(invalid)?;
        let end = reply_addr.checked_add(PROTOCOL_ALIGN).ok_or_else(invalid)?;
        let reply_offset = offset.checked_add(PROTOCOL_ALIGN).ok_or_else(invalid)?;
        let mut map_page = |start: u64, prot: i32, off: u64| -> io::Result<NonNull<u8>> {
            // SAFETY: 映射先于任何视图访问；失败时调用方放弃整个地址空间。
            unsafe {
                space.map([
                    start,
                    PROTOCOL_ALIGN,
                    prot as u64,
                    (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                    file,
                    off,
                ])
            }
            .map_err(io::Error::other)?;
            NonNull::new(space.host_address(start, PROTOCOL_ALIGN)? as *mut u8).ok_or_else(invalid)
        };
        let channel = Self {
            request: map_page(address, libc::PROT_READ, offset)?,
            reply: map_page(reply_addr, libc::PROT_READ | libc::PROT_WRITE, reply_offset)?,
        };
        if channel.req_seq().load(Ordering::Acquire) != 0 {
            return Err(invalid());
        }
        space.pin_protocol(&[address..reply_addr, reply_addr..end])?;
        Ok(channel)
    }

    pub(super) fn req_seq(&self) -> &AtomicU32 {
        // SAFETY: request 页按页对齐映射且包含 MAPPING_REQUEST_REQ_SEQ_OFFSET。
        unsafe {
            &*self
                .request
                .as_ptr()
                .add(MAPPING_REQUEST_REQ_SEQ_OFFSET)
                .cast()
        }
    }

    fn ack_seq(&self) -> &AtomicU32 {
        // SAFETY: reply 页按页对齐映射且包含 MAPPING_REPLY_ACK_SEQ_OFFSET。
        unsafe { &*self.reply.as_ptr().add(MAPPING_REPLY_ACK_SEQ_OFFSET).cast() }
    }

    fn ret_slot(&self) -> &AtomicU64 {
        // SAFETY: reply 页按页对齐映射且包含 MAPPING_REPLY_RET_OFFSET。
        unsafe { &*self.reply.as_ptr().add(MAPPING_REPLY_RET_OFFSET).cast() }
    }

    fn read_request(&self) -> (u64, [u64; 6]) {
        // SAFETY: Sentry 在更新 req_seq (Release) 之前写完 sysno/args，且串行等待回复。
        unsafe {
            let sysno = self
                .request
                .as_ptr()
                .add(MAPPING_REQUEST_SYSNO_OFFSET)
                .cast::<u64>()
                .read_volatile();
            let args = self
                .request
                .as_ptr()
                .add(MAPPING_REQUEST_ARGS_OFFSET)
                .cast::<[u64; 6]>()
                .read_volatile();
            (sysno, args)
        }
    }

    /// 串行服务来自 Sentry 的映射系统调用，直至 `control.is_stopping()`。
    ///
    /// # Safety
    /// 同一时刻只有一条服务线程调用，且在返回前底层映射与 `AddressSpace` 保持存活。
    pub unsafe fn serve(
        &self,
        control: &RunControl,
        mut dispatch: impl FnMut(u64, [u64; 6]) -> io::Result<i64>,
    ) -> io::Result<()> {
        let mut delivered = 0u32;
        loop {
            if control.is_stopping() {
                return Ok(());
            }
            let seq = self.req_seq().load(Ordering::Acquire);
            if seq == delivered {
                futex::wait(self.req_seq(), delivered, futex::Scope::Shared)?;
                continue;
            }
            if seq == 0 || (seq & !MAPPING_SEQ_MASK) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid mapping request seq={seq:#x} delivered={delivered:#x}"),
                ));
            }
            let (sysno, args) = self.read_request();
            let result = dispatch(sysno, args)?;
            self.ret_slot().store(result as u64, Ordering::Relaxed);
            if control.is_stopping() {
                return Ok(());
            }
            self.publish_ack(seq)?;
            delivered = seq;
        }
    }

    fn publish_ack(&self, seq: u32) -> io::Result<()> {
        let ack = self.ack_seq();
        let mut cur = ack.load(Ordering::Acquire);
        loop {
            let next = (cur & MAPPING_DEAD_BIT) | seq;
            match ack.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(prev) => {
                    if prev & MAPPING_SENTRY_WAITING != 0 {
                        futex::wake(ack, 1, futex::Scope::Shared)?;
                    }
                    return Ok(());
                }
                Err(actual) => cur = actual,
            }
        }
    }

    /// 关闭时直接唤醒睡在只读 Page 0 `req_seq` 上的本地服务线程；
    /// Sentry 仅睡在 Page 1 `ack_seq`，绝不会发生误唤醒。
    pub fn wake_for_shutdown(&self) -> io::Result<usize> {
        futex::wake(self.req_seq(), 1, futex::Scope::Shared)
    }
}
