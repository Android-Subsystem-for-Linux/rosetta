use super::*;
use crate::{
    ir::ExitKind,
    runtime::{
        Stop,
        gate::{AccessFault, Gate},
        protocol::Context,
        signal::Fault as ExecutionFault,
    },
    state::Frame,
};
use asl_abi_shim::{ExecutionEvent, ExecutionExit};
use std::collections::HashMap;

// x16 是 enter 返回时的 AAPCS64 易失寄存器。A64 信号送达保留 x16，
// executor 因此能在第一条处理器指令前完成同一个 guest 调用的写回。
const WRITEBACK_COOKIE_TAG: u64 = 0xfffd_0000_0000_0000;
const WRITEBACK_COOKIE_MASK: u64 = 0xffff_0000_0000_0000;
const WRITEBACK_REGISTER: usize = 16;

#[derive(Default)]
pub(super) struct Writebacks {
    sequence: u64,
    // Context 槽回收时没有通知。每槽最多保留一份，新的写回会覆盖已退出任务的旧记录。
    // 恢复同时匹配槽和 cookie，分派到其他 executor 线程也可继续。
    slots: HashMap<u32, (u64, Writeback)>,
}

struct Writeback {
    frame: Box<Frame>,
    event: ExecutionEvent,
    completion: Option<ExecutionFault>,
    address: u64,
}

impl Writebacks {
    fn insert(&mut self, id: u32, writeback: Writeback) -> io::Result<u64> {
        self.sequence += 1;
        if self.sequence & WRITEBACK_COOKIE_MASK != 0 {
            return Err(io::Error::other(
                "execution writeback cookie space exhausted",
            ));
        }
        let cookie = WRITEBACK_COOKIE_TAG | self.sequence;
        self.slots.insert(id, (cookie, writeback));
        Ok(cookie)
    }

    fn take(&mut self, id: u32, cookie: u64) -> Option<Writeback> {
        if self.slots.get(&id).is_some_and(|entry| entry.0 == cookie) {
            self.slots.remove(&id).map(|(_, writeback)| writeback)
        } else {
            None
        }
    }
}

impl State {
    pub(super) fn execution_transition(
        &self,
        frame: &mut Frame,
        kind: ExitKind,
    ) -> io::Result<Option<ExecutionFault>> {
        // SAFETY: Hosted 只在已安装信号处置的执行线程上处理出口；Frame 窗口来自
        // 本 State 的地址空间。
        let result = unsafe {
            match kind {
                ExitKind::ExecutionEnter => Gate::enter(frame),
                ExitKind::ExecutionReturn => Gate::bridge_return(frame),
                ExitKind::ExecutionSyscallResume => Gate::syscall_resume(frame),
                ExitKind::ExecutionCall => Gate::callback_call(frame),
                ExitKind::ExecutionEnterPacked => Gate::enter_packed(frame),
                _ => Err(io::Error::other(format!(
                    "invalid execution transition {kind:?}"
                ))),
            }
        };
        if let Err(error) = result {
            let Some(access) = Self::access(&error) else {
                return Err(error);
            };
            if access.write && self.code_write_page(access.address)?.is_some() {
                return Ok(None);
            }
            return self.execution_access_fault(access).map(Some);
        }
        Ok(None)
    }

    /// 命中直通白名单且本线程未置 `DISABLE_DIRECT_SYSCALL` 时返回目标 A64 系统调用号。
    pub(super) fn direct_syscall_target(&self, frame: &Frame) -> Option<u16> {
        use asl_abi_shim::{
            EXECUTION_SYSCALL_SLOTS, EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL, ExecutionConfig,
        };
        if frame.isa() != crate::source::Isa::X64
            || frame.execution.state.registers == 0
            || frame.execution.packed != 0
            || frame.execution.state.flags & EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL != 0
        {
            return None;
        }
        let index = usize::try_from(frame.gpr[0]).ok()?;
        if index >= EXECUTION_SYSCALL_SLOTS {
            return None;
        }
        ExecutionConfig::decode_syscall(
            self.syscall_map[index].load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// 高频 x64 SYSCALL 直通前的 L1 预写：把当前 x64 状态落盘到公开视图，并将 304 B
    /// `ExecutionCall` 写入 A64 栈 `sp_rec`。监视页写故障原地解除并重试；真实缺页或栈界
    /// 异常返回 `Ok(None)`，由调用方无副作用回退到常规 `ExecutionExit::Syscall`。
    pub(super) fn prepare_x64_direct_syscall(
        &self,
        frame: &Frame,
    ) -> io::Result<Option<(u64, u64)>> {
        let Some(sp_rec) = frame
            .execution
            .resume
            .sp
            .checked_sub(crate::state::ExecutionCall::STACK_STRIDE)
        else {
            return Ok(None);
        };
        let sp_rec = sp_rec & !15;
        loop {
            // SAFETY: 与 execution_transition 相同。
            match unsafe { Gate::export_view(frame) } {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => return Ok(None),
                Err(error) => {
                    let Some(access) = Self::access(&error) else {
                        return Err(error);
                    };
                    if self.code_write_page(access.address)?.is_none() {
                        return Ok(None);
                    }
                }
            }
        }
        loop {
            // SAFETY: 与 execution_transition 相同。
            match unsafe { Gate::write_stack_call(frame, sp_rec) } {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => return Ok(None),
                Err(error) => {
                    let Some(access) = Self::access(&error) else {
                        return Err(error);
                    };
                    if self.code_write_page(access.address)?.is_none() {
                        return Ok(None);
                    }
                }
            }
        }
        Ok(Some((sp_rec, frame.execution.syscall_resume_address())))
    }

    /// Context 交回 Sentry 前调用：Sentry 只保留 A64 架构现场。
    /// 监视页写故障原地解除并重试；真实未映射/不可写栈页转为 guest `SIGSEGV`，不终止执行线程。
    pub(super) fn execution_park(&self, frame: &mut Frame) -> io::Result<Option<ExecutionFault>> {
        loop {
            // SAFETY: 与 execution_transition 相同。
            let Err(error) = (unsafe { Gate::park(frame) }) else {
                return Ok(None);
            };
            let Some(access) = Self::access(&error) else {
                return Err(error);
            };
            if access.write && self.code_write_page(access.address)?.is_some() {
                continue;
            }
            return self.execution_access_fault(access).map(Some);
        }
    }

    pub(super) fn execution_boundary(stop: Stop) -> Option<ExecutionEvent> {
        let (exit, detail) = match stop {
            Stop::Boundary(ExitKind::Syscall) => (ExecutionExit::Syscall, 0),
            Stop::Boundary(ExitKind::X64Interrupt { vector, length }) => (
                ExecutionExit::Interrupt,
                u64::from(vector) | (u64::from(length) << 8),
            ),
            Stop::Boundary(ExitKind::X86SegmentLoad { segment, selector }) => (
                ExecutionExit::SegmentLoad,
                asl_abi_shim::encode_segment_load(segment, selector),
            ),
            Stop::Boundary(ExitKind::UnsupportedInstruction) => (ExecutionExit::Unsupported, 0),
            _ => return None,
        };
        Some(ExecutionEvent { exit, detail })
    }

    pub(super) fn execution_exit<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        event: ExecutionEvent,
        completion: Option<ExecutionFault>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        if let Some(fault) = self.export_execution(context.frame_mut(), event)? {
            let writeback = Writeback {
                frame: Box::new(context.frame().clone()),
                event,
                completion,
                address: fault.address(),
            };
            context
                .frame_mut()
                .resume_execution(event.exit as u64, event.detail);
            return self.defer_writeback(context, writeback, fault);
        }
        self.finish_execution_exit(context, completion)
    }

    pub(super) fn resume_writeback<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        let cookie = context.frame().gpr[WRITEBACK_REGISTER];
        if cookie & WRITEBACK_COOKIE_MASK != WRITEBACK_COOKIE_TAG {
            return Ok(Some(context));
        }
        let writeback = self
            .writebacks
            .lock()
            .expect("execution writebacks poisoned")
            .take(context.id(), cookie);
        let Some(mut writeback) = writeback else {
            return Ok(Some(context));
        };
        if let Some(fault) = self.export_execution(&mut writeback.frame, writeback.event)? {
            // Sentry 已将无法建立映射的故障交付给真实 handler 时，调用方的 RW
            // 视图契约已失效。继续交付同一页会在执行 handler 前重复故障。
            if context.frame().pc != writeback.frame.execution.resume.pc
                && matches!(context.frame().gpr[0] as i32, libc::SIGSEGV | libc::SIGBUS)
                && writeback.address == fault.address()
            {
                return Err(io::Error::other(format!(
                    "execution state is not writable at {:#x}",
                    fault.address()
                )));
            }
            writeback.address = fault.address();
            return self.defer_writeback(context, writeback, fault);
        }
        context.frame_mut().gpr[WRITEBACK_REGISTER] = writeback.frame.gpr[WRITEBACK_REGISTER];
        self.finish_execution_exit(context, writeback.completion)
    }

    #[cold]
    fn defer_writeback<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        writeback: Writeback,
        fault: ExecutionFault,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        let cookie = self
            .writebacks
            .lock()
            .expect("execution writebacks poisoned")
            .insert(context.id(), writeback)?;
        context.frame_mut().gpr[WRITEBACK_REGISTER] = cookie;
        context.complete(Stop::Fault(fault), &self.control)?;
        Ok(None)
    }

    fn finish_execution_exit<'a, 'q>(
        &'q self,
        context: Context<'a, 'q>,
        completion: Option<ExecutionFault>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        if let Some(fault) = completion {
            context.complete(Stop::Fault(fault), &self.control)?;
            Ok(None)
        } else {
            Ok(Some(context))
        }
    }

    fn export_execution(
        &self,
        frame: &mut Frame,
        event: ExecutionEvent,
    ) -> io::Result<Option<ExecutionFault>> {
        loop {
            // SAFETY: Hosted 的执行线程已安装信号处置；窗口随同一地址空间存活。
            let Err(error) = (unsafe { Gate::leave(frame, event) }) else {
                return Ok(None);
            };
            let Some(access) = Self::access(&error) else {
                return Err(error);
            };
            if self.code_write_page(access.address)?.is_none() {
                return self.execution_access_fault(access).map(Some);
            }
        }
    }

    fn access(error: &io::Error) -> Option<&AccessFault> {
        error.get_ref()?.downcast_ref()
    }

    fn execution_access_fault(&self, access: &AccessFault) -> io::Result<ExecutionFault> {
        let mapped = self
            .space
            .lock()
            .expect("hosted address space poisoned")
            .mapping(access.address)?
            .is_some();
        let code = if mapped {
            linux_raw_sys::general::SEGV_ACCERR
        } else {
            linux_raw_sys::general::SEGV_MAPERR
        };
        let mut fault = ExecutionFault::software(libc::SIGSEGV, code as i32, access.address);
        fault.syndrome = Some(
            (0x24 << 26)
                | (1 << 25)
                | (u64::from(access.write) << 6)
                | if mapped { 0xf } else { 0x7 },
        );
        Ok(fault)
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
