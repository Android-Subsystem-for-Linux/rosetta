//! 转交非当前 guest 的宿主信号，保留原 handler、默认终止与一次性处置语义。

use super::*;

impl Registration {
    fn require_action(signal: i32, action: &libc::sigaction) {
        // SAFETY: `action` 为有效只读 `sigaction`，在异步信号处理器内调用 `sigaction` 为异步信号安全。
        if unsafe { libc::sigaction(signal, action, std::ptr::null_mut()) } != 0 {
            // 进程处置已无法保持其契约；不能反复返回故障指令，或继续用
            // 错误的 child-reaping 规则。这里只用 async-signal-safe 终止。
            // SAFETY: `_exit` 为异步信号安全终止调用。
            unsafe { libc::_exit(128 + signal) };
        }
    }

    /// 将非当前 guest 的宿主信号转发给安装前的原处置。
    ///
    /// # Safety
    /// 须在 `SA_SIGINFO` 信号处理上下文中调用，且 `info` 与 `raw` 指向内核交付的有效信号帧数据。
    pub(super) unsafe fn forward(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
        let Some(index) = SIGNALS.iter().position(|candidate| *candidate == signal) else {
            return;
        };
        // SAFETY: `OLD[index]` 在 `install` 成功后永久有效，按 Acquire 读取对应发布内容。
        let Some(old) = (unsafe { OLD[index].load(Ordering::Acquire).as_ref() }) else {
            return;
        };
        let handler = old.action.sa_sigaction;
        if handler == libc::SIG_IGN {
            return;
        }
        if handler == libc::SIG_DFL
            || (old.action.sa_flags & libc::SA_RESETHAND != 0
                && old.reset.swap(true, Ordering::AcqRel))
        {
            // SIGCHLD 默认忽略。重设全局 SIG_DFL 会卸掉所有执行线程的
            // 控制 dispatcher；逻辑忽略即可，包含一次性旧 handler 的后继。
            if signal == libc::SIGCHLD {
                return;
            }
            // SAFETY: `libc::sigaction` 为纯 POD C 结构体，全零初始化后设置 `SIG_DFL` 与空掩码。
            let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
            action.sa_sigaction = libc::SIG_DFL;
            // SAFETY: `action.sa_mask` 为有效局部栈对象。
            unsafe {
                libc::sigemptyset(&mut action.sa_mask);
            }
            Self::require_action(signal, &action);
            // 同步故障返回后由内核在原位置重发，保留真实 fault address。
            // 用户发送的异步信号需要显式重新递送，不能吞掉默认终止。
            // SAFETY: `info` 来自内核交付的 `SA_SIGINFO` 参数，指向有效 `siginfo_t`。
            if unsafe { (*info).si_code } <= 0 {
                // SAFETY: `tgkill(getpid(), gettid(), signal)` 均为异步信号安全系统调用。
                unsafe {
                    libc::syscall(
                        libc::SYS_tgkill,
                        libc::getpid(),
                        libc::syscall(libc::SYS_gettid),
                        signal,
                    );
                }
            }
            return;
        }
        if old.action.sa_flags & libc::SA_SIGINFO != 0 {
            // SAFETY: 原处置带 `SA_SIGINFO` 且非 `SIG_IGN`/`SIG_DFL`，`handler` 为三参函数指针。
            let handler: unsafe extern "C" fn(i32, *mut libc::siginfo_t, *mut libc::c_void) =
                unsafe { core::mem::transmute(handler) };
            // SAFETY: 沿用内核交付的信号参数调用原 `SA_SIGINFO` 处理器。
            unsafe {
                handler(signal, info, raw);
            }
        } else {
            // SAFETY: 原处置未带 `SA_SIGINFO` 且非 `SIG_IGN`/`SIG_DFL`，`handler` 为单参函数指针。
            let handler: unsafe extern "C" fn(i32) = unsafe { core::mem::transmute(handler) };
            // SAFETY: 调用原信号处理器。
            unsafe {
                handler(signal);
            }
        }
    }
}
