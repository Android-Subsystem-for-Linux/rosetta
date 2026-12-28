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
    unsafe fn forward_pending(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
        unsafe { Self::forward(signal, info, raw) };
        // 控制信号可能嵌套在旧 handler 内：它当时不能跳出 Rust，只留下
        // sticky pending。旧 handler 返回后，必须用外层真实 guest 现场
        // 再检查，不能因为 pipe 已由内层读空而回到无限 guest 循环。
        let _after_handler_errno = Errno::save();
        unsafe { Self::control(raw) };
    }

    pub(super) unsafe extern "C" fn handle(
        signal: i32,
        info: *mut libc::siginfo_t,
        raw: *mut libc::c_void,
    ) {
        let mut errno = Errno::save();
        if signal == libc::SIGCHLD {
            // Linux 对有专属 code 的信号用 SI_SIGIO 区分 fasync；普通 child
            // 通知仍转交原链。标准信号可合并，所以转交后也须读控制 pipe。
            if unsafe { (*info).si_code } == libc::SI_SIGIO && unsafe { Self::control(raw) } {
                return;
            }
            errno.restore();
            errno.restore = false;
            unsafe { Self::forward_pending(signal, info, raw) };
            return;
        }
        let code = unsafe { (*info).si_code };
        // 用户投递的信号可能恰好打断生成码，但不是该指令产生的故障。
        // 它们的 siginfo union 也不包含同步访存的 si_addr。
        if code <= 0 {
            errno.restore();
            errno.restore = false;
            unsafe {
                Self::forward_pending(signal, info, raw);
            }
            return;
        }
        // Only ordinary source access faults belong to the leaf. A positive
        // si_code alone also includes asynchronous MTE/machine-check reports.
        let source_fault = match signal {
            libc::SIGSEGV => matches!(
                code as u32,
                linux_raw_sys::general::SEGV_MAPERR | linux_raw_sys::general::SEGV_ACCERR
            ),
            libc::SIGBUS => matches!(code, libc::BUS_ADRALN | libc::BUS_ADRERR | libc::BUS_OBJERR),
            _ => false,
        };
        if source_fault {
            let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
            if let Some(fixup) = asm::source_read_fixup(context.uc_mcontext.pc) {
                // This leaf has no Rust frame or guest state to unwind. Return
                // through its normal C ABI; unrelated host loads still forward.
                context.uc_mcontext.pc = match fixup {
                    asm::AccessFixup::Resume(pc) => pc,
                    asm::AccessFixup::CopyFault(pc) => {
                        // SAFETY: The kernel supplied siginfo for a synchronous access fault.
                        context.uc_mcontext.regs[0] = unsafe { (*info).si_addr() } as u64;
                        pc
                    }
                };
                return;
            }
        }
        // 在读取和恢复 ucontext 前取得本次内核交付的同步 siginfo 值。
        // 用户投递的信号不进入此处，不能读其 union 为访存地址。
        let captured = unsafe { SignalInfo::from_kernel(info) };
        let native_address = captured.address();
        // Bionic 的 pthread_getspecific 只查询已存在的线程数据，不分配、
        // 不加锁；未登记的宿主线程得到空指针。这里不能用会惰性初始化
        // 的 Rust thread_local!，也不依赖 Bionic 私有 TLS 槽位。
        if let Some(slot) = unsafe { Self::current().as_ref() }
            && let Some(active) = unsafe { slot.active.load(Ordering::Acquire).as_ref() }
        {
            let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
            if signal == libc::SIGTRAP && context.uc_mcontext.pc == asm::soft_mmu_abort_brk() {
                let resume_pc = context.uc_mcontext.regs[16];
                if let Some((executable, offset)) = unsafe { active.owner(resume_pc) } {
                    slot.active.store(std::ptr::null_mut(), Ordering::Release);
                    // SAFETY: active 已撤下，当前 handler 独占本次调用的栈槽与内核 ucontext。
                    unsafe {
                        Self::capture_soft_mmu_abort(
                            active, context, executable, offset, resume_pc,
                        );
                    }
                    return;
                }
            }
            if let Some((executable, offset)) = unsafe { active.owner(context.uc_mcontext.pc) } {
                // 同线程恢复期间不允许递归使用正在改写的记录。
                slot.active.store(std::ptr::null_mut(), Ordering::Release);
                // SAFETY: active 已撤下，当前 handler 独占本次调用的栈槽与内核 ucontext。
                unsafe {
                    Self::capture_fault(
                        active,
                        context,
                        executable,
                        offset,
                        signal,
                        code,
                        captured,
                        native_address,
                    );
                }
                return;
            }
        }
        errno.restore();
        errno.restore = false;
        unsafe {
            Self::forward_pending(signal, info, raw);
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn capture_soft_mmu_abort(
        active: &Active,
        raw: &mut libc::ucontext_t,
        executable: PendingExecutable,
        offset: u32,
        resume_pc: u64,
    ) {
        let mut context = SignalContext::new(raw);
        // SAFETY: active 已撤下，当前 handler 独占本次调用栈槽；x16 保存跨页跳板精确续点。
        match context.capture() {
            Ok(mut native) => unsafe {
                native.pc = resume_pc;
                *active.pending.get() = Some(PendingRecovery {
                    executable,
                    offset,
                    native,
                    kind: RecoveryKind::Interrupt,
                });
            },
            Err(error) => unsafe {
                *active.failed.get() = Some(SignalFailure::Context(error));
            },
        }
        unsafe { active.redirect(&mut context, true) };
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "outlined signal fault capture avoids bloating the hot SIGCHLD handler stack frame"
    )]
    unsafe fn capture_fault(
        active: &Active,
        raw: &mut libc::ucontext_t,
        executable: PendingExecutable,
        offset: u32,
        signal: i32,
        code: i32,
        captured: SignalInfo,
        native_address: u64,
    ) {
        let mut context = SignalContext::new(raw);
        // SAFETY: 当前线程持有活产物与栈上 Active；信号侧只捕获定长寄存器现场，
        // 不分配、不取锁，紧凑恢复表在 redirect 返回普通栈后再解码。
        match context.capture() {
            Ok(native) => unsafe {
                *active.pending.get() = Some(PendingRecovery {
                    executable,
                    offset,
                    native,
                    kind: RecoveryKind::Fault {
                        signal,
                        code,
                        captured,
                        native_address,
                    },
                });
            },
            Err(error) => unsafe {
                *active.failed.get() = Some(SignalFailure::Context(error));
            },
        }
        unsafe { active.redirect(&mut context, false) };
    }
}
