use super::*;
use crate::{
    ir::ExitKind,
    runtime::{gate::Gate, signal::Fault as ExecutionFault},
    state::Frame,
    x64rt::{X64EMU_STATE_SIZE, X64rtEvent, X64rtExit, layout::x64emu_s},
};

impl State {
    pub(super) fn x64rt_transition(&self, frame: &mut Frame, kind: ExitKind) -> io::Result<()> {
        // SAFETY: Hosted 只在已安装信号处置的执行线程上处理出口；Frame 窗口来自
        // 本 State 的地址空间。
        unsafe {
            match kind {
                ExitKind::X64rtEnter => Gate::enter(frame),
                ExitKind::X64rtReturn => Gate::bridge_return(frame),
                _ => Err(io::Error::other("invalid x64rt gate transition")),
            }
        }
    }

    /// Context 交回 Sentry 前调用：Sentry 只保留 A64 架构现场。
    pub(super) fn x64rt_park(&self, frame: &mut Frame) -> io::Result<()> {
        // SAFETY: 与 x64rt_transition 相同。
        unsafe { Gate::park(frame) }
    }

    pub(super) fn x64rt_syscall(&self, frame: &mut Frame) -> io::Result<()> {
        self.x64rt_return(
            frame,
            X64rtEvent {
                exit: X64rtExit::Syscall,
                detail: 0,
            },
        )
    }

    pub(super) fn x64rt_return(&self, frame: &mut Frame, event: X64rtEvent) -> io::Result<()> {
        // SAFETY: 与 x64rt_transition 相同。
        unsafe { Gate::leave(frame, event) }
    }

    /// 返回 Some 表示 shim 已识别的 x64 软件事件，不能再交给 Sentry 变成宿主信号。
    /// None 是实际内存/原生故障，仍由 Sentry 完成后回到 Box64 的原生信号处理器。
    pub(super) fn x64rt_fault_event(fault: &ExecutionFault) -> Option<X64rtEvent> {
        if fault.native_pc.is_some() || fault.signal() == libc::SIGCHLD {
            return None;
        }
        let exit = match fault.signal() {
            libc::SIGTRAP if fault.code() == libc::SI_KERNEL => X64rtExit::Breakpoint,
            libc::SIGBUS if fault.code() == libc::SI_KERNEL => X64rtExit::StackFault,
            libc::SIGSEGV
                if fault.code() == libc::SI_KERNEL
                    || fault.syndrome == Some(crate::runtime::execution::X64_SOFTWARE_GP_ESR) =>
            {
                X64rtExit::GeneralProtection
            }
            libc::SIGFPE if fault.code() == linux_raw_sys::general::FPE_INTDIV as i32 => {
                X64rtExit::DivideError
            }
            libc::SIGFPE => X64rtExit::FloatingPoint,
            _ => return None,
        };
        Some(X64rtEvent {
            exit,
            detail: if exit == X64rtExit::FloatingPoint {
                fault.code() as u64
            } else {
                0
            },
        })
    }
}

const _: () = assert!(size_of::<x64emu_s>() >= X64EMU_STATE_SIZE);
