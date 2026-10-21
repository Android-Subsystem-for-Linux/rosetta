//! 内核同步故障归属、现场恢复与宿主处置链转交；信号侧不分配、不取锁。

use super::*;
use crate::runtime::context::SignalContext;

struct Errno {
    address: *mut i32,
    value: i32,
    restore: bool,
}

impl Errno {
    fn save() -> Self {
        #[cfg(target_os = "android")]
        let address = unsafe { libc::__errno() };
        #[cfg(target_os = "linux")]
        let address = unsafe { libc::__errno_location() };
        Self {
            address,
            value: unsafe { *address },
            restore: true,
        }
    }
    fn restore(&self) {
        unsafe {
            *self.address = self.value;
        }
    }
}

impl Drop for Errno {
    fn drop(&mut self) {
        if self.restore {
            self.restore();
        }
    }
}

impl Registration {
    pub(super) unsafe extern "C" fn handle(
        signal: i32,
        info: *mut libc::siginfo_t,
        raw: *mut libc::c_void,
    ) {
        let mut errno = Errno::save();
        let code = unsafe { (*info).si_code };
        // 用户投递的信号可能恰好打断生成码，但不是该指令产生的故障。
        // 它们的 siginfo union 也不包含同步访存的 si_addr。
        if code <= 0 {
            errno.restore();
            errno.restore = false;
            unsafe {
                Self::forward(signal, info, raw);
            }
            return;
        }
        // 在读取和恢复 ucontext 前取得本次内核交付的同步 siginfo 值。
        // 用户投递的信号不进入此处，不能读其 union 为访存地址。
        let captured = unsafe { SignalInfo::from_kernel(info) };
        let native_address = captured.address();
        // Bionic 的 pthread_getspecific 只查询已存在的线程数据，不分配、
        // 不加锁；未登记的宿主线程得到空指针。这里不能用会惰性初始化
        // 的 Rust thread_local!，也不依赖 Bionic 私有 TLS 槽位。
        let key = OWNER.get().and_then(|result| result.as_ref().ok());
        if let Some(slot) =
            key.and_then(|key| unsafe { libc::pthread_getspecific(*key).cast::<Slot>().as_ref() })
            && let Some(active) = unsafe { slot.active.load(Ordering::Acquire).as_ref() }
        {
            let executable = unsafe { &*active.executable };
            let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
            let base = executable.mapping.execute.as_ptr() as u64 + executable.offset as u64;
            if let Some(offset) = context.uc_mcontext.pc.checked_sub(base)
                && offset < executable.artifact.code().len() as u64
            {
                // 同线程恢复期间不允许递归使用正在改写的记录。
                slot.active.store(std::ptr::null_mut(), Ordering::Release);
                let mut context = SignalContext::new(context);
                let saved = unsafe { &mut *active.frame };
                let result = context
                    .capture()
                    .map_err(SignalFailure::from)
                    .and_then(|native| {
                        executable
                            .artifact
                            .recover(offset as u32, &native, saved)
                            .map_err(SignalFailure::from)
                            .map(|frame| (native, frame))
                    });
                if let Ok((native, recovered)) = result {
                    let points = executable.artifact.state_points();
                    let index = points
                        .partition_point(|point| point.start <= offset as u32)
                        .checked_sub(1);
                    let point = index
                        .and_then(|index| points.get(index))
                        .filter(|point| (offset as u32) < point.end);
                    let guest_memory = point.is_some_and(|point| point.memory);
                    let address = if guest_memory {
                        native_address.wrapping_sub(saved.window_base)
                    } else {
                        recovered.pc
                    };
                    match captured.with_fault_address(address) {
                        None => unsafe {
                            *active.failed.get() = Some(SignalFailure::SignalInfo { signal, code });
                        },
                        Some(_)
                            if !guest_memory && matches!(signal, libc::SIGSEGV | libc::SIGBUS) =>
                        unsafe {
                            *active.failed.get() = Some(SignalFailure::Internal {
                                signal,
                                pc: native.pc,
                            });
                        },
                        Some(captured) => unsafe {
                            *active.fault.get() =
                                Some(Fault::native(captured, native.pc, native.syndrome));
                        },
                    }
                    *saved = recovered;
                } else if let Err(error) = result {
                    unsafe {
                        *active.failed.get() = Some(error);
                    }
                }
                let dit = saved.isa() == crate::source::Isa::A64
                    && executable.artifact.target().guest_a64().dit();
                context.redirect(asm::fault_return_address(dit), active.frame as u64);
                return;
            }
        }
        errno.restore();
        errno.restore = false;
        unsafe {
            Self::forward(signal, info, raw);
        }
    }
}
