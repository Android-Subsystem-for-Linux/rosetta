//! 当前原生线程独占的信号栈；先解除内核引用，再释放唯一地址所有者。
use crate::runtime::memory::Reservation;
use std::{io, mem::ManuallyDrop};

pub(super) struct Stack {
    memory: ManuallyDrop<Reservation>,
    previous: libc::stack_t,
}

impl Stack {
    pub fn install() -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EOVERFLOW);
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page < 0 {
            return Err(io::Error::last_os_error());
        }
        let page = usize::try_from(page)
            .ok()
            .filter(|page| *page != 0)
            .ok_or_else(|| io::Error::other("invalid signal stack page size"))?;
        // 较老内核不提供这个 auxv，使用该平台 UAPI 的静态最小值。
        // 为两份内核帧及 handler 工作区留空间，按需提交，热路径不查询。
        let minimum =
            (unsafe { libc::getauxval(libc::AT_MINSIGSTKSZ) } as usize).max(libc::MINSIGSTKSZ);
        let size = minimum
            .checked_mul(2)
            .and_then(|size| size.checked_add(64 * 1024))
            .ok_or_else(invalid)?
            .max(128 * 1024)
            .checked_add(page - 1)
            .ok_or_else(invalid)?
            / page
            * page;
        let mut memory = Reservation::new(size)?;
        memory.protect(0, size, libc::PROT_READ | libc::PROT_WRITE)?;
        let stack = libc::stack_t {
            ss_sp: memory.base() as *mut libc::c_void,
            ss_flags: 0,
            ss_size: size,
        };
        let mut previous: libc::stack_t = unsafe { std::mem::zeroed() };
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
        if unsafe { libc::sigaltstack(&self.previous, std::ptr::null_mut()) } == 0 {
            unsafe { ManuallyDrop::drop(&mut self.memory) };
        } else {
            // EPERM 等错误表示内核可能仍引用本栈，不能制造悬空的 ss_sp。
            let error = io::Error::last_os_error();
            log::error!("failed to restore signal stack; retaining its mapping: {error}");
        }
    }
}
