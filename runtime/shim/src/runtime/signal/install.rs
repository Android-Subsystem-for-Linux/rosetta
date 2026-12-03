//! Process actions are installed once; previous native dispositions stay authoritative.
use super::*;

impl Registration {
    pub(super) fn install() -> Result<(), i32> {
        for (index, signal) in SIGNALS.into_iter().enumerate() {
            let mut old: libc::sigaction = unsafe { core::mem::zeroed() };
            if unsafe { libc::sigaction(signal, std::ptr::null(), &mut old) } != 0 {
                return Self::rollback(index);
            }
            let mut action = old;
            action.sa_sigaction = Self::handle as *const () as usize;
            // A64 生成码运行时硬件 SP 指向 guest 栈，内核必须改用本线程登记的
            // 信号栈，不能把信号帧写进 guest 内存或因 guest SP 无效而失败。
            // 这对其他线程的影响是：它们若有 sigaltstack（Bionic 线程默认
            // 有），这六个信号的处理也在其上运行；没有时不受影响。
            action.sa_flags =
                (action.sa_flags & !libc::SA_RESETHAND) | libc::SA_SIGINFO | libc::SA_ONSTACK;
            // Linux 的显式 SIG_IGN 与默认忽略在 waitpid 语义上不同。
            // 换成 dispatcher 后仍须保留显式忽略的自动回收行为。
            if signal == libc::SIGCHLD && old.sa_sigaction == libc::SIG_IGN {
                action.sa_flags |= libc::SA_NOCLDWAIT;
            }
            OLD[index].store(
                Box::into_raw(Box::new(Previous {
                    action: old,
                    reset: AtomicBool::new(false),
                })),
                Ordering::Release,
            );
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Self::rollback(index);
            }
        }
        Ok(())
    }

    fn rollback(installed: usize) -> Result<(), i32> {
        let error = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        for (index, signal) in SIGNALS.into_iter().enumerate().take(installed) {
            if let Some(old) = unsafe { OLD[index].load(Ordering::Acquire).as_ref() } {
                unsafe {
                    libc::sigaction(signal, &old.action, std::ptr::null_mut());
                }
            }
        }
        Err(error)
    }
}
