//! `platform/asl` 共享内存协议的 Rust 执行端实现：
//! 单段连续协议区（MappingChannel + DispatchQueue + ContextSlot[4096]），
//! 全部偏移与常量由 `//tools/hosted-abi` 自 Go `contracts/abi/go/hosted` 生成。

mod mapping;
mod payload;
mod queue;
mod slot;

pub use mapping::MappingChannel;
pub use queue::DispatchQueue;
pub use slot::{Context, Thread};

use crate::runtime::{abi::*, files::FileResource, memory::AddressSpace};
use std::{io, ptr::NonNull, sync::atomic::Ordering};

/// 单段连续协议共享区视图；不拥有底层文件或地址空间，仅在 `AddressSpace` 存活期间固定协议页。
pub struct ProtocolRegion {
    mapping: MappingChannel,
    queue: DispatchQueue,
}

impl ProtocolRegion {
    /// 一次性将 `memory_file_id` 自 `protocol_file_offset` 起的 `PROTOCOL_BYTES` 映射至
    /// `[STUB_START, STUB_END)`（Page 0 只读 `MappingRequest`，其余读写），并固定协议页。
    ///
    /// # Safety
    /// 调用方保证本视图及其派生的 `Thread`/`Context` 先于 `space` 销毁，且来源文件在存续期间不缩短。
    pub unsafe fn map(
        space: &mut AddressSpace,
        file: u64,
        offset: u64,
        memory: &FileResource,
        deep_sleep: u64,
    ) -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        if !offset.is_multiple_of(PROTOCOL_ALIGN) {
            return Err(invalid());
        }
        let file_end = offset.checked_add(PROTOCOL_BYTES).ok_or_else(invalid)?;
        let stat = rustix::fs::fstat(memory.file())?;
        if stat.st_size < 0 || (stat.st_size as u64) < file_end {
            return Err(invalid());
        }

        let ro_start = STUB_START;
        let rw_start = STUB_START + PROTOCOL_ALIGN;
        let rw_len = PROTOCOL_BYTES - PROTOCOL_ALIGN;

        // SAFETY: 冷引导期映射先于任何执行线程和协议视图访问；失败时调用方放弃整个地址空间。
        unsafe {
            space.map([
                ro_start,
                PROTOCOL_ALIGN,
                libc::PROT_READ as u64,
                (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                file,
                offset,
            ])
        }
        .map_err(io::Error::other)?;
        // SAFETY: 同上；[rw_start, STUB_END) 与只读请求页不重叠且位于已保留的 stub 窗口内。
        unsafe {
            space.map([
                rw_start,
                rw_len,
                (libc::PROT_READ | libc::PROT_WRITE) as u64,
                (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                file,
                offset + PROTOCOL_ALIGN,
            ])
        }
        .map_err(io::Error::other)?;

        let request = NonNull::new(space.host_address(ro_start, PROTOCOL_ALIGN)? as *mut u8)
            .ok_or_else(invalid)?;
        let rw_base =
            NonNull::new(space.host_address(rw_start, rw_len)? as *mut u8).ok_or_else(invalid)?;

        // SAFETY: 偏移来自 wire 编译期断言，全部位于 [rw_start, STUB_END) 连续映射内。
        let reply = rw_base;
        let queue_ptr = unsafe {
            NonNull::new_unchecked(
                rw_base
                    .as_ptr()
                    .add((DISPATCH_QUEUE_OFFSET - PROTOCOL_ALIGN) as usize),
            )
        };
        let slots_ptr = unsafe {
            NonNull::new_unchecked(
                rw_base
                    .as_ptr()
                    .add((CONTEXT_SLOTS_OFFSET - PROTOCOL_ALIGN) as usize),
            )
        };

        let mapping = MappingChannel::from_raw(request, reply);
        if mapping.req_seq().load(Ordering::Acquire) != 0 {
            return Err(invalid());
        }
        space.pin_protocol(&[ro_start..rw_start, rw_start..STUB_END])?;
        Ok(Self {
            mapping,
            queue: DispatchQueue::from_raw(queue_ptr, slots_ptr, deep_sleep),
        })
    }

    pub fn mapping(&self) -> &MappingChannel {
        &self.mapping
    }

    pub fn queue(&self) -> &DispatchQueue {
        &self.queue
    }
}

/// ARM64 显式 `yield` 让步：避免 `std::hint::spin_loop()` 在 ARM64 上编译为重型 `ISB`。
#[inline(always)]
pub(super) fn cpu_yield() {
    // SAFETY: `yield` 是无副作用的微架构自旋提示指令。
    unsafe {
        core::arch::asm!("yield", options(nomem, nostack, preserves_flags));
    }
}

/// 与 Go `ticks_arm64.s::cputicks` 相同的 ARM64 虚拟计数器。
#[inline(always)]
pub(super) fn ticks() -> u64 {
    let value: u64;
    // SAFETY: 读取 EL0 架构虚拟计数器 CNTVCT_EL0，带 ISB 序列化以匹配 Sentry 口径。
    unsafe {
        core::arch::asm!(
            "isb",
            "mrs {value}, cntvct_el0",
            value = out(reg) value,
            options(nomem, nostack, preserves_flags),
        );
    }
    value
}
