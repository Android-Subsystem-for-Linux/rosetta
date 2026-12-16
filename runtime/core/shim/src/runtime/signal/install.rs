//! Process actions are installed once; previous native dispositions stay authoritative.
use super::*;

impl Registration {
    pub(super) fn install() -> Result<(), i32> {
        for (index, signal) in SIGNALS.into_iter().enumerate() {
            // SAFETY: `libc::sigaction` 为纯 POD C 结构体，全零初始化有效。
            let mut old: libc::sigaction = unsafe { core::mem::zeroed() };
            // SAFETY: 仅查询原处置，`old` 为有效可写栈对象。
            if unsafe { libc::sigaction(signal, std::ptr::null(), &mut old) } != 0 {
                return Self::rollback(index, index);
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
            // SAFETY: `action` 为合法 `SA_SIGINFO` 处置且 `OLD[index]` 已先发布原处置。
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Self::rollback(index, index + 1);
            }
        }
        Ok(())
    }

    fn rollback(installed: usize, stored: usize) -> Result<(), i32> {
        let error = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        for (index, signal) in SIGNALS.into_iter().enumerate().take(stored) {
            let ptr = OLD[index].load(Ordering::Acquire);
            if !ptr.is_null() {
                if index < installed {
                    // SAFETY: `ptr` 指向 `install` 写入的有效 `Previous`，此处恢复原信号处置。
                    unsafe {
                        libc::sigaction(signal, &(*ptr).action, std::ptr::null_mut());
                    }
                }
                OLD[index].store(std::ptr::null_mut(), Ordering::Release);
                // SAFETY: 对应信号已恢复原处置（或从未安装），`ptr` 来自 `Box::into_raw`，
                // 此处唯一回收以防止安装失败时泄漏堆内存。
                unsafe {
                    drop(Box::from_raw(ptr));
                }
            }
        }
        Err(error)
    }
}
