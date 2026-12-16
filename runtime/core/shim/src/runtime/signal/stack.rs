//! 当前原生线程独占的信号栈；先解除内核引用，再释放唯一地址所有者。
use crate::runtime::memory::Reservation;
use std::{io, mem::ManuallyDrop};

pub(super) struct Stack {
    memory: ManuallyDrop<Reservation>,
    previous: libc::stack_t,
}

impl Stack {
    pub fn install() -> io::Result<Self> {
        // SAFETY: sysconf(_SC_PAGESIZE) 无内存安全前提。
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        // 较老内核不提供这个 auxv，使用该平台 UAPI 的静态最小值。
        // 为两份内核帧及 handler 工作区留空间，按需提交，热路径不查询。
        // SAFETY: getauxval(AT_MINSIGSTKSZ) 无内存安全前提。
        let minimum =
            (unsafe { libc::getauxval(libc::AT_MINSIGSTKSZ) } as usize).max(libc::MINSIGSTKSZ);
        let size = (minimum * 2 + 64 * 1024)
            .max(128 * 1024)
            .next_multiple_of(page);
        let mut memory = Reservation::new(size)?;
        memory.protect(0, size, libc::PROT_READ | libc::PROT_WRITE)?;
        let stack = libc::stack_t {
            ss_sp: memory.base() as *mut libc::c_void,
            ss_flags: 0,
            ss_size: size,
        };
        // SAFETY: `libc::stack_t` 为纯 POD C 结构体，由下方 `sigaltstack` 写入旧值。
        let mut previous: libc::stack_t = unsafe { std::mem::zeroed() };
        // SAFETY: `memory` 已按 RW 映射覆盖 `size` 字节，且随返回的 `Stack` 保持存活。
        if unsafe { libc::sigaltstack(&stack, &mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            memory: ManuallyDrop::new(memory),
            previous,
        })
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        // SAFETY: `self.previous` 来自匹配的 `sigaltstack` 调用，先解除内核对 `self.memory` 的引用。
        if unsafe { libc::sigaltstack(&self.previous, std::ptr::null_mut()) } == 0 {
            // SAFETY: 内核已不再引用本信号栈，且 `Drop` 仅执行一次，可安全释放 `self.memory`。
            unsafe { ManuallyDrop::drop(&mut self.memory) };
        } else {
            // EPERM 等错误表示内核可能仍引用本栈，不能制造悬空的 ss_sp。
            let error = io::Error::last_os_error();
            log::error!("failed to restore signal stack; retaining its mapping: {error}");
        }
    }
}
