//! 既定 hosted 引导消息；结构只从 proto/ 生成，不复制字段或替代调度协议。
#![forbid(unsafe_code)]

mod generated {
    include!(concat!(env!("OUT_DIR"), "/rosetta.hosted.rs"));
}

pub use generated::{ExecutorBootstrap as Bootstrap, ExecutorReady as Ready};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("stub 地址或线程布局无效")]
    Threads,
    #[error("stub 协议区顺序或范围无效")]
    Regions,
    #[error("stub 文件或调度配置无效")]
    Configuration,
}

impl Bootstrap {
    /// 校验引导几何与整数溢出；映射各协议区时仍须核对真实结构尺寸。
    /// 这里的 4KiB 是现有 guest ABI 页粒度，不代替宿主 mmap 对齐要求。
    pub fn validate_geometry(&self) -> Result<(), LayoutError> {
        const PAGE: u64 = 4096;
        if self.stub_start >= self.stub_end
            || !self.stub_start.is_multiple_of(PAGE)
            || !self.stub_end.is_multiple_of(PAGE)
            || self.maximum_threads == 0
            || self.per_thread_memory == 0
            || !self.per_thread_memory.is_multiple_of(PAGE)
            || !self.sysmsg_stack.is_multiple_of(PAGE)
        {
            return Err(LayoutError::Threads);
        }
        let thread_end = self
            .per_thread_memory
            .checked_mul(u64::from(self.maximum_threads))
            .and_then(|length| self.sysmsg_stack.checked_add(length))
            .ok_or(LayoutError::Threads)?;
        if self.sysmsg_stack < self.stub_start
            || thread_end > self.context_queue
            || self.syscall_stub_address < self.sysmsg_stack
            || self.syscall_stub_address >= thread_end
            || !(self.syscall_stub_address - self.sysmsg_stack)
                .is_multiple_of(self.per_thread_memory)
            || self
                .shared_stack_offset
                .checked_add(self.message_offset)
                .is_none_or(|offset| offset >= self.per_thread_memory)
        {
            return Err(LayoutError::Threads);
        }
        if !(self.context_queue < self.spinning_queue
            && self.spinning_queue < self.context_region
            && self.context_region < self.stub_end)
            || [self.context_queue, self.spinning_queue, self.context_region]
                .iter()
                .any(|address| !address.is_multiple_of(PAGE))
        {
            return Err(LayoutError::Regions);
        }
        if self.memory_file_id < 0
            || self.memory_descriptor_id == 0
            || !self.syscall_file_offset.is_multiple_of(PAGE)
            || !self.minimum_capacity.is_multiple_of(PAGE)
            || self.deep_sleep_ticks == 0
            || !(-20..=20).contains(&self.thread_priority)
        {
            return Err(LayoutError::Configuration);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
