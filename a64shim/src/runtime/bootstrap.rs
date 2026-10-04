//! 由宿主控制面一次性交付的配置。它描述上游 stub 的地址布局;
//! 不是 guest 调度协议,后续调度仍只使用原版 sysmsg。
#![forbid(unsafe_code)]

#[derive(Clone, Debug, uniffi::Record)]
pub struct Bootstrap {
    pub minimum_capacity: u64,
    pub stub_start: u64,
    pub stub_end: u64,
    pub context_queue: u64,
    pub context_region: u64,
    pub spinning_queue: u64,
    pub sysmsg_stack: u64,
    pub per_thread_memory: u64,
    pub shared_stack_offset: u64,
    pub message_offset: u64,
    pub syscall_file_offset: u64,
    pub syscall_stub_address: u64,
    pub memory_file_id: i32,
    pub deep_sleep_ticks: u64,
    pub maximum_threads: u32,
    pub hwcap1: u64,
    pub hwcap2: u64,
    pub thread_priority: i32,
    #[cfg(feature = "probe")]
    pub cache_directory: String,
}

impl Bootstrap {
    /// 只在启动时核对布局一致性;翻译代码不发射 guest 地址边界检查。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.stub_start >= self.stub_end
            || self.stub_start & 4095 != 0
            || self.stub_end & 4095 != 0
            || self.maximum_threads == 0
            || self.maximum_threads > 129
            || self.deep_sleep_ticks == 0
            || self.per_thread_memory == 0
            || self.per_thread_memory & 4095 != 0
        {
            return Err("stub 引导配置不完整");
        }
        for (address, length) in [
            (self.context_queue, crate::abi::shm::QUEUE_BYTES as u64),
            (self.context_region, crate::abi::shm::CONTEXT_BYTES as u64),
            (self.spinning_queue, 4096),
            (self.syscall_stub_address, 8192),
        ] {
            if address < self.stub_start
                || address & 4095 != 0
                || address
                    .checked_add(length)
                    .is_none_or(|end| end > self.stub_end)
            {
                return Err("stub 协议区不在引导布局内");
            }
        }
        if self.syscall_file_offset & 4095 != 0
            || self.memory_file_id < 0
            || !(-20..=20).contains(&self.thread_priority)
        {
            return Err("stub 文件配置不完整");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct Ready {
    pub capacity: u64,
    pub pid: i32,
    pub syscall_tid: i32,
}
