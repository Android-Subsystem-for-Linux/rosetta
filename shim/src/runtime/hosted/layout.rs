//! Hosted 引导时核对真实 Go ABI 的完整占用；运行期不重复扫描布局。

use crate::{bootstrap::Bootstrap, runtime::abi::*};
use std::io;

impl Bootstrap {
    pub(super) fn validate_hosted(&self) -> io::Result<()> {
        const _: () = {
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
        };
        self.validate_geometry()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        // Go 的 nativeThreads 为 1..=128；另一个槽专供 syscall 双页。
        if !(2..=129).contains(&self.maximum_threads)
            || self.minimum_capacity > self.stub_start
            || self.per_thread_memory != SYSMSG__PER_THREAD_MEM_SIZE as u64
            || self.shared_stack_offset != SYSMSG__PER_THREAD_SHARED_STACK_OFFSET as u64
            || self.message_offset != SYSMSG__MSG_OFFSET_FROM_SHARED_STACK as u64
        {
            return Err(invalid());
        }
        let end = |start: u64, length: u64| start.checked_add(length).ok_or_else(invalid);
        let queue_end = end(self.context_queue, CONTEXT_QUEUE_SIZE as u64)?;
        let spinning_end = end(self.spinning_queue, SYSMSG__SPINNING_QUEUE_MEM_SIZE as u64)?;
        const CONTEXT_BYTES: u64 = SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64
            * SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES as u64;
        let context_end = end(self.context_region, CONTEXT_BYTES)?;
        end(
            self.syscall_file_offset,
            SYSTRAP_SYSCALL_THREAD_MESSAGE_SIZE as u64,
        )?;
        if queue_end > self.spinning_queue
            || spinning_end > self.context_region
            || context_end > self.stub_end
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// 引导已核对整个线程区和槽内偏移，合法 ID 的消息地址必在该区内。
    pub(super) fn message_address(&self, id: u32) -> io::Result<u64> {
        if id >= self.maximum_threads {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let slot = self.sysmsg_stack + self.per_thread_memory * u64::from(id);
        // syscall 槽的第二页是回复页，不能再按普通线程映射私有栈。
        if slot == self.syscall_stub_address {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        Ok(slot + self.shared_stack_offset + self.message_offset)
    }
}

#[cfg(test)]
mod tests;
