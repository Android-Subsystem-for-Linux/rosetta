//! 既定 hosted 引导消息；静态协议布局由 `tools/hosted-abi` 在编译期从
//! `contracts/abi/go/hosted` 生成，IPC 只传运行时参数。
#![forbid(unsafe_code)]

use crate::abi::*;
use std::ops::Range;

#[allow(clippy::all, clippy::pedantic, clippy::nursery)]
mod generated {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/asl.hosted.rs"));
}

pub use generated::{
    DescriptorImport, DescriptorKind, ExecutorBootstrap as Bootstrap, ExecutorReady as Ready,
    FilesUpdate, SourceBinding,
};

const MIN_THREADS: u32 = 1;
const MAX_THREADS: u32 = 128;

const _: () = {
    assert!(GUEST_PAGE_SIZE == 4096);
    assert!(PROTOCOL_ALIGN == 16384);
    assert!(PROTOCOL_ALIGN.is_multiple_of(GUEST_PAGE_SIZE));
    assert!(MAPPING_REQUEST_SIZE as u64 <= PROTOCOL_ALIGN);
    assert!(MAPPING_REPLY_SIZE as u64 <= PROTOCOL_ALIGN);
    assert!(DISPATCH_QUEUE_SIZE as u64 == DISPATCH_QUEUE_BYTES);
    assert!(CONTEXT_SLOT_SIZE as u64 == CONTEXT_SLOT_STRIDE);
    assert!(MAX_CONTEXTS + 1 == MAX_CONTEXT_SLOTS);
    assert!(CONTEXT_SLOTS_BYTES == MAX_CONTEXT_SLOTS as u64 * CONTEXT_SLOT_STRIDE);
    assert!(PROTOCOL_BYTES == CONTEXT_SLOTS_OFFSET + CONTEXT_SLOTS_BYTES);
    assert!(PROTOCOL_BYTES.is_multiple_of(PROTOCOL_ALIGN));
    assert!(STUB_START.is_multiple_of(PROTOCOL_ALIGN));
    assert!(STUB_END == STUB_START + PROTOCOL_BYTES);
    assert!(MAPPING_REQUEST_OFFSET == 0);
    assert!(MAPPING_REPLY_OFFSET == PROTOCOL_ALIGN);
    assert!(DISPATCH_QUEUE_OFFSET == 2 * PROTOCOL_ALIGN);
    assert!(CONTEXT_SLOTS_OFFSET.is_multiple_of(PROTOCOL_ALIGN));
    assert!(DISPATCH_QUEUE_OFFSET + DISPATCH_QUEUE_BYTES <= CONTEXT_SLOTS_OFFSET);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("执行线程配置无效: maximum_threads={maximum_threads}")]
    Threads { maximum_threads: u32 },
    #[error("执行线程槽号无效: id={id}, maximum_threads={maximum_threads}")]
    ThreadSlot { id: u32, maximum_threads: u32 },
    #[error("进程优先级越界: nice={nice}, expected={min_nice}..={max_nice}")]
    ProcessPriority {
        nice: i32,
        min_nice: i32,
        max_nice: i32,
    },
    #[error(
        "协议文件或调度配置无效: minimum_capacity={minimum_capacity:#x}, protocol_file_offset={protocol_file_offset:#x}, memory_file_id={memory_file_id}, memory_descriptor_id={memory_descriptor_id}, deep_sleep_ticks={deep_sleep_ticks}, thread_priority={thread_priority}"
    )]
    Configuration {
        minimum_capacity: u64,
        protocol_file_offset: u64,
        memory_file_id: i32,
        memory_descriptor_id: u64,
        deep_sleep_ticks: u64,
        thread_priority: i32,
    },
}

impl Bootstrap {
    pub const GUEST_PAGE_SIZE: u64 = GUEST_PAGE_SIZE;
    pub const PROTOCOL_ALIGN: u64 = PROTOCOL_ALIGN;
    pub const STUB_START: u64 = STUB_START;
    pub const MAX_PROCESS_NICE: i32 = 19;

    /// 校验 IPC 边界传入的运行时参数；静态布局不变量已由编译期断言保证。
    /// `deep_sleep_ticks == 0` 合法，表示单核或显式关闭亲和自旋。
    pub fn validate(&self) -> Result<(), LayoutError> {
        if !(MIN_THREADS..=MAX_THREADS).contains(&self.maximum_threads) {
            return Err(LayoutError::Threads {
                maximum_threads: self.maximum_threads,
            });
        }
        let protocol_end = self.protocol_file_offset.checked_add(PROTOCOL_BYTES);
        if self.memory_file_id < 0
            || self.memory_descriptor_id == 0
            || !self.protocol_file_offset.is_multiple_of(PROTOCOL_ALIGN)
            || protocol_end.is_none()
            || !self.minimum_capacity.is_multiple_of(PROTOCOL_ALIGN)
            || self.minimum_capacity > Self::STUB_START
            || !(-20..=20).contains(&self.thread_priority)
        {
            return Err(LayoutError::Configuration {
                minimum_capacity: self.minimum_capacity,
                protocol_file_offset: self.protocol_file_offset,
                memory_file_id: self.memory_file_id,
                memory_descriptor_id: self.memory_descriptor_id,
                deep_sleep_ticks: self.deep_sleep_ticks,
                thread_priority: self.thread_priority,
            });
        }
        Ok(())
    }

    pub fn stub_range(&self) -> Range<u64> {
        STUB_START..STUB_END
    }

    pub fn validate_thread_id(&self, id: u32) -> Result<(), LayoutError> {
        if id >= self.maximum_threads {
            return Err(LayoutError::ThreadSlot {
                id,
                maximum_threads: self.maximum_threads,
            });
        }
        Ok(())
    }

    pub fn base_nice(&self) -> i32 {
        self.thread_priority.min(Self::MAX_PROCESS_NICE)
    }

    /// 校验 `setProcessPriority` 目标 nice：严格限制在 `[base_nice, 19]`，只降不升。
    pub fn validate_process_priority(&self, nice: i32) -> Result<(), LayoutError> {
        let min_nice = self.base_nice();
        if !(min_nice..=Self::MAX_PROCESS_NICE).contains(&nice) {
            return Err(LayoutError::ProcessPriority {
                nice,
                min_nice,
                max_nice: Self::MAX_PROCESS_NICE,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
