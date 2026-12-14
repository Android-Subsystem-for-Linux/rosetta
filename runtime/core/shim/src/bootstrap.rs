//! 既定 hosted 引导消息；静态 stub 布局由 `tools/hosted-abi` 在编译期生成，
//! IPC 只传运行时参数，不复制上游常量。
#![forbid(unsafe_code)]

use crate::abi::*;
use std::ops::Range;

#[allow(clippy::all, clippy::pedantic, clippy::nursery)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/rosetta.hosted.rs"));
}

pub use generated::{
    DescriptorImport, ExecutorBootstrap as Bootstrap, ExecutorReady as Ready, FilesUpdate,
    SourceBinding,
};

/// Go 的 `nativeThreads` 为 `1..=128`，另加 1 个专供 syscall 双页的槽。
const MIN_THREADS: u32 = 2;
const MAX_THREADS: u32 = 129;
const PAGE: u64 = SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET as u64;
const PER_THREAD_MEMORY: u64 = SYSMSG__PER_THREAD_MEM_SIZE as u64;
const MESSAGE_OFFSET_IN_SLOT: u64 =
    SYSMSG__PER_THREAD_SHARED_STACK_OFFSET as u64 + SYSMSG__MSG_OFFSET_FROM_SHARED_STACK as u64;
const CONTEXT_BYTES: u64 = SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64
    * SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES as u64;

const _: () = {
    assert!(PAGE == 4096);
    assert!(SYSMSG__PER_THREAD_PRIVATE_STACK_OFFSET >= SYSMSG__GUARD_SIZE);
    assert!(
        SYSMSG__PER_THREAD_PRIVATE_STACK_OFFSET + SYSMSG__PER_THREAD_PRIVATE_STACK_SIZE
            <= SYSMSG__PER_THREAD_SHARED_STACK_OFFSET
    );
    assert!(
        SYSMSG__PER_THREAD_SHARED_STACK_OFFSET + SYSMSG__PER_THREAD_SHARED_STACK_SIZE
            <= SYSMSG__PER_THREAD_MEM_SIZE
    );
    assert!(
        SYSMSG__MSG_OFFSET_FROM_SHARED_STACK + MSG_SIZE as i64
            <= SYSMSG__PER_THREAD_SHARED_STACK_SIZE
    );
    assert!(SYSTRAP_SYSCALL_THREAD_MESSAGE_SIZE <= SYSMSG__PER_THREAD_MEM_SIZE);
    assert!(THREAD_CONTEXT_SIZE <= SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT);
    assert!(SYSTRAP_MAX_GUEST_CONTEXTS + 1 == SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES as i64);
    assert!(SYSTRAP_HOSTED_STUB_START.is_multiple_of(PAGE));
    assert!(SYSTRAP_HOSTED_SYSMSG_STACK >= SYSTRAP_HOSTED_STUB_START);
    assert!(SYSTRAP_HOSTED_SYSMSG_STACK.is_multiple_of(PAGE));
    assert!(PER_THREAD_MEMORY.is_multiple_of(PAGE));
    assert!(SYSTRAP_HOSTED_CONTEXT_REGION_OFFSET.is_multiple_of(PAGE));
    assert!(
        SYSTRAP_HOSTED_CONTEXT_REGION_OFFSET
            >= CONTEXT_QUEUE_SIZE as u64 + SYSMSG__SPINNING_QUEUE_MEM_SIZE as u64
    );
    assert!(SYSTRAP_HOSTED_STUB_END_OFFSET.is_multiple_of(PAGE));
    assert!(SYSTRAP_HOSTED_STUB_END_OFFSET >= SYSTRAP_HOSTED_CONTEXT_REGION_OFFSET + CONTEXT_BYTES);
    let Some(max_queue) =
        SYSTRAP_HOSTED_SYSMSG_STACK.checked_add(PER_THREAD_MEMORY * MAX_THREADS as u64)
    else {
        panic!("hosted context queue overflows u64");
    };
    assert!(
        max_queue
            .checked_add(SYSTRAP_HOSTED_STUB_END_OFFSET)
            .is_some()
    );
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error(
        "stub 线程配置无效: maximum_threads={maximum_threads}, syscall_sysmsg_id={syscall_sysmsg_id}"
    )]
    Threads {
        maximum_threads: u32,
        syscall_sysmsg_id: u32,
    },
    #[error(
        "stub 线程槽号无效: id={id}, maximum_threads={maximum_threads}, syscall_sysmsg_id={syscall_sysmsg_id}"
    )]
    ThreadSlot {
        id: u32,
        maximum_threads: u32,
        syscall_sysmsg_id: u32,
    },
    #[error(
        "stub 文件或调度配置无效: minimum_capacity={minimum_capacity:#x}, syscall_file_offset={syscall_file_offset:#x}, memory_file_id={memory_file_id}, memory_descriptor_id={memory_descriptor_id}, deep_sleep_ticks={deep_sleep_ticks}, thread_priority={thread_priority}"
    )]
    Configuration {
        minimum_capacity: u64,
        syscall_file_offset: u64,
        memory_file_id: i32,
        memory_descriptor_id: u64,
        deep_sleep_ticks: u64,
        thread_priority: i32,
    },
}

impl Bootstrap {
    pub const STUB_START: u64 = SYSTRAP_HOSTED_STUB_START;

    /// 校验 IPC 边界传入的运行时参数；静态布局不变量已由编译期断言保证。
    pub fn validate(&self) -> Result<(), LayoutError> {
        if !(MIN_THREADS..=MAX_THREADS).contains(&self.maximum_threads)
            || self.syscall_sysmsg_id >= self.maximum_threads
        {
            return Err(LayoutError::Threads {
                maximum_threads: self.maximum_threads,
                syscall_sysmsg_id: self.syscall_sysmsg_id,
            });
        }
        let syscall_end = self
            .syscall_file_offset
            .checked_add(SYSTRAP_SYSCALL_THREAD_MESSAGE_SIZE as u64);
        if self.memory_file_id < 0
            || self.memory_descriptor_id == 0
            || !self.syscall_file_offset.is_multiple_of(PAGE)
            || syscall_end.is_none()
            || !self.minimum_capacity.is_multiple_of(PAGE)
            || self.minimum_capacity > Self::STUB_START
            || self.deep_sleep_ticks == 0
            || !(-20..=20).contains(&self.thread_priority)
        {
            return Err(LayoutError::Configuration {
                minimum_capacity: self.minimum_capacity,
                syscall_file_offset: self.syscall_file_offset,
                memory_file_id: self.memory_file_id,
                memory_descriptor_id: self.memory_descriptor_id,
                deep_sleep_ticks: self.deep_sleep_ticks,
                thread_priority: self.thread_priority,
            });
        }
        Ok(())
    }

    pub fn stub_range(&self) -> Range<u64> {
        Self::STUB_START..(self.context_queue() + SYSTRAP_HOSTED_STUB_END_OFFSET)
    }

    pub fn context_queue(&self) -> u64 {
        SYSTRAP_HOSTED_SYSMSG_STACK + PER_THREAD_MEMORY * u64::from(self.maximum_threads)
    }

    pub fn context_region(&self) -> u64 {
        self.context_queue() + SYSTRAP_HOSTED_CONTEXT_REGION_OFFSET
    }

    pub fn syscall_stub_address(&self) -> u64 {
        SYSTRAP_HOSTED_SYSMSG_STACK + PER_THREAD_MEMORY * u64::from(self.syscall_sysmsg_id)
    }

    /// 合法执行线程槽的 Msg 逻辑地址；syscall 槽的第二页是回复页，不能再按普通线程映射私有栈。
    pub fn message_address(&self, id: u32) -> Result<u64, LayoutError> {
        if id >= self.maximum_threads || id == self.syscall_sysmsg_id {
            return Err(LayoutError::ThreadSlot {
                id,
                maximum_threads: self.maximum_threads,
                syscall_sysmsg_id: self.syscall_sysmsg_id,
            });
        }
        Ok(
            SYSTRAP_HOSTED_SYSMSG_STACK
                + PER_THREAD_MEMORY * u64::from(id)
                + MESSAGE_OFFSET_IN_SLOT,
        )
    }
}

#[cfg(test)]
mod tests;
