//! 转交非当前 guest 的宿主信号，保留原 handler、默认终止与一次性处置语义。

use super::*;

impl Registration {
    fn require_action(signal: i32, action: &libc::sigaction) {
        if unsafe { libc::sigaction(signal, action, std::ptr::null_mut()) } != 0 {
            // 进程处置已无法保持其契约；不能反复返回故障指令，或继续用
            // 错误的 child-reaping 规则。这里只用 async-signal-safe 终止。
            unsafe { libc::_exit(128 + signal) };
        }
    }

    pub(super) unsafe fn forward(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
        let Some(index) = SIGNALS.iter().position(|candidate| *candidate == signal) else {
            return;
        };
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
            let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
            action.sa_sigaction = libc::SIG_DFL;
            unsafe {
                libc::sigemptyset(&mut action.sa_mask);
            }
            Self::require_action(signal, &action);
            // 同步故障返回后由内核在原位置重发，保留真实 fault address。
            // 用户发送的异步信号需要显式重新递送，不能吞掉默认终止。
            if unsafe { (*info).si_code } <= 0 {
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
            let handler: unsafe extern "C" fn(i32, *mut libc::siginfo_t, *mut libc::c_void) =
                unsafe { core::mem::transmute(handler) };
            unsafe {
                handler(signal, info, raw);
            }
        } else {
            let handler: unsafe extern "C" fn(i32) = unsafe { core::mem::transmute(handler) };
            unsafe {
                handler(signal);
            }
        }
    }
}
