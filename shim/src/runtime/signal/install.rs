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
            // SA_ONSTACK 也影响未登记的 ART/宿主线程，必须保留原选择。
            // 当前生成码始终使用有效 host SP，不能为未来 native-SP 候选
            // 提前改变全进程的旧 handler 栈语义。
            action.sa_flags = (action.sa_flags & !libc::SA_RESETHAND) | libc::SA_SIGINFO;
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
