use super::*;
use crate::{
    execution::{ExecutionEvent, ExecutionExit},
    ir::ExitKind,
    runtime::{gate::Gate, signal::Fault as ExecutionFault},
    state::Frame,
};

impl State {
    pub(super) fn execution_transition(&self, frame: &mut Frame, kind: ExitKind) -> io::Result<()> {
        // SAFETY: Hosted 只在已安装信号处置的执行线程上处理出口；Frame 窗口来自
        // 本 State 的地址空间。
        unsafe {
            match kind {
                ExitKind::ExecutionEnter => Gate::enter(frame),
                ExitKind::ExecutionReturn => Gate::bridge_return(frame),
                _ => Err(io::Error::other(format!(
                    "invalid execution transition {kind:?}"
                ))),
            }
        }
    }

    /// Context 交回 Sentry 前调用：Sentry 只保留 A64 架构现场。
    pub(super) fn execution_park(&self, frame: &mut Frame) -> io::Result<()> {
        // SAFETY: 与 execution_transition 相同。
        unsafe { Gate::park(frame) }
    }

    pub(super) fn execution_return(
        &self,
        frame: &mut Frame,
        exit: ExecutionExit,
        detail: u64,
    ) -> io::Result<()> {
        // SAFETY: 与 execution_transition 相同。
        unsafe { Gate::leave(frame, ExecutionEvent { exit, detail }) }
    }

    /// 返回 Some 表示 shim 已识别的 x64 软件事件，不能再交给 Sentry 变成宿主信号。
    /// None 是实际内存/原生故障，仍由 Sentry 交付给调用方的 A64 信号处理器。
    pub(super) fn execution_fault_event(fault: &ExecutionFault) -> Option<(ExecutionExit, u64)> {
        if fault.native_pc.is_some() || fault.signal() == libc::SIGCHLD {
            return None;
        }
        let exit = match fault.signal() {
            libc::SIGTRAP if fault.code() == libc::SI_KERNEL => ExecutionExit::Breakpoint,
            libc::SIGSEGV
                if fault.code() == libc::SI_KERNEL
                    || fault.syndrome == Some(crate::runtime::execution::X64_SOFTWARE_GP_ESR) =>
            {
                ExecutionExit::GeneralProtection
            }
            libc::SIGFPE if fault.code() == linux_raw_sys::general::FPE_INTDIV as i32 => {
                ExecutionExit::DivideError
            }
            libc::SIGFPE => ExecutionExit::FloatingPoint,
            _ => return None,
        };
        let detail = if exit == ExecutionExit::FloatingPoint {
            fault.code() as u64
        } else {
            0
        };
        Some((exit, detail))
    }
}
