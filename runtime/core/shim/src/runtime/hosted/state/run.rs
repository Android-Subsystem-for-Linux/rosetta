use super::source::Entry;
use super::*;
use crate::{
    ir::ExitKind,
    runtime::{
        ExecutionThread, Fault, Stop,
        protocol::{Context, Thread},
    },
    source::Isa,
    state::Frame,
};
use shim_abi::{ExecutionEvent, ExecutionExit};

impl State {
    pub(in super::super) fn run<'q>(
        &'q self,
        thread: &mut Thread<'q>,
        execution: &mut ExecutionThread,
    ) -> io::Result<()> {
        let mut collect_epoch = 0u64;
        while let Some(context) = thread.wait(&self.control)? {
            if self.control.take_collect(&mut collect_epoch) {
                execution.clear_recovery_cache();
                crate::runtime::purge_thread_heap();
            }
            if let Some(range) = self.take_sentry_write(context.id()) {
                self.sentry_writes(range);
            }
            let Some(mut context) = self.resume_writeback(context)? else {
                continue;
            };
            // 写故障后待重试 store 写入的页；见 [`State::entry`]。
            let mut written = None;
            loop {
                let Some(permit) = self.control.enter()? else {
                    return Ok(());
                };
                let pc = context.frame().pc;
                let isa = context.frame().isa();
                // 热路径：持执行许可直接借用跳转表准入产物，省去 4 次原子 Arc 引用计数操作；
                // 保留 source.rs 的写重试与 A64 对齐前置守卫。
                let stop = if written.is_none()
                    && !(isa == Isa::A64 && !pc.is_multiple_of(4))
                    // SAFETY: 整个借用期持续持 `permit`，至下方 `drop(permit)` 之前产物不被回收。
                    && let Some(code) = unsafe { self.admissions.get_ref(isa, pc) }
                {
                    let frame = context.frame_mut();
                    frame.window_size = self.window_size;
                    frame.syscall_map = self.syscall_map.as_ptr() as u64;
                    // SAFETY: 当前持有 `permit` 且 `code` 来自本进程活跃跳转表，窗口与控制源在本次调用期间存活。
                    unsafe {
                        context.execute(
                            execution,
                            code,
                            self.window_base,
                            &self.control,
                            Some(self.admissions.tables()),
                        )
                    }
                    .inspect_err(|error| log::error!("hosted execution failed before context release: cid={} pc={:#x} syscall={} error={error:?}", context.id(), context.frame().pc, context.frame().gpr[8]))?
                } else {
                    let entry = self.entry(execution, pc, isa, written);
                    if let Ok(Entry::Code(..)) = entry {
                        written = None;
                    }
                    match entry {
                        Ok(entry @ (Entry::Retry | Entry::Full(_))) => {
                            if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                                stop
                            } else {
                                drop(permit);
                                if let Entry::Full(epoch) = entry {
                                    self.flush_code(epoch)?;
                                }
                                continue;
                            }
                        }
                        Ok(Entry::Code(code, base, tables)) => {
                            let frame = context.frame_mut();
                            frame.window_size = self.window_size;
                            frame.syscall_map = self.syscall_map.as_ptr() as u64;
                            // SAFETY: 当前持有 `permit` 且 `code`/`tables` 在本次调用期间存活。
                            unsafe {
                                context.execute(execution, &code, base, &self.control, Some(&tables))
                            }
                            .inspect_err(|error| log::error!("hosted execution failed before context release: cid={} pc={:#x} syscall={} error={error:?}", context.id(), context.frame().pc, context.frame().gpr[8]))?
                        }
                        Ok(Entry::Event(stop)) => context
                            .poll_interrupt(execution, &self.control)?
                            .unwrap_or(stop),
                        Err(error) => {
                            if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                                stop
                            } else {
                                log::error!(
                                    "hosted source failed before context release: cid={} pc={:#x} syscall={} error={error:?}",
                                    context.id(),
                                    context.frame().pc,
                                    context.frame().gpr[8]
                                );
                                return Err(error);
                            }
                        }
                    }
                };
                drop(permit);
                // 任何返回 Rust 的出口都先交付本次原生调用暂存的 IC 行。
                let pending = (context.frame().ic_count as usize).min(Frame::IC_LINES);
                if pending != 0 {
                    let mut lines = [0u64; Frame::IC_LINES];
                    lines[..pending].copy_from_slice(&context.frame().ic_lines[..pending]);
                    context.frame_mut().ic_count = 0;
                    self.invalidate_lines(&lines[..pending])?;
                }
                if context.frame().isa() == Isa::X64 {
                    if stop == Stop::Boundary(ExitKind::Syscall)
                        && let Some(a64_nr) = self.direct_syscall_target(context.frame())
                        && let Some((sp_rec, resume_pc)) =
                            self.prepare_x64_direct_syscall(context.frame())?
                    {
                        let gpr = context.frame().gpr;
                        self.mark_sentry_write(
                            context.id(),
                            u64::from(a64_nr),
                            [gpr[7], gpr[6], gpr[2], gpr[10], gpr[8], gpr[9]],
                        );
                        context.complete_x64_direct_syscall(
                            a64_nr,
                            sp_rec,
                            resume_pc,
                            &self.control,
                        )?;
                        break;
                    }
                    if stop == Stop::Boundary(ExitKind::ExecutionCallbackReturn) {
                        let detail = context.frame().gpr[0];
                        let Some(resumed) = self.execution_exit(
                            context,
                            ExecutionEvent {
                                exit: ExecutionExit::Returned,
                                detail,
                            },
                            None,
                        )?
                        else {
                            break;
                        };
                        context = resumed;
                        continue;
                    }
                    if let Some(event) = Self::execution_boundary(stop) {
                        let Some(resumed) = self.execution_exit(context, event, None)? else {
                            break;
                        };
                        context = resumed;
                        continue;
                    }
                }
                match stop {
                    Stop::Boundary(
                        kind @ (ExitKind::ExecutionEnter
                        | ExitKind::ExecutionReturn
                        | ExitKind::ExecutionSyscallResume
                        | ExitKind::ExecutionCall),
                    ) => {
                        if let Some(fault) = self.execution_transition(context.frame_mut(), kind)? {
                            Self::execution_park(context.frame_mut())?;
                            context.complete(Stop::Fault(fault), &self.control)?;
                            break;
                        }
                    }
                    Stop::Boundary(ExitKind::ExecutionSyscallRestart) => {
                        let cid = context.id();
                        let frame = context.frame_mut();
                        frame.pc = frame.pc.wrapping_add(4);
                        let number = frame.gpr[8];
                        let args = [
                            frame.gpr[0],
                            frame.gpr[1],
                            frame.gpr[2],
                            frame.gpr[3],
                            frame.gpr[4],
                            frame.gpr[5],
                        ];
                        self.mark_sentry_write(cid, number, args);
                        Self::execution_park(frame)?;
                        context.complete(Stop::Boundary(ExitKind::Syscall), &self.control)?;
                        break;
                    }
                    Stop::Fault(fault) => {
                        if let Some(page) = self.code_write(&fault)? {
                            written = Some(page);
                            continue;
                        }
                        if let Some(resumed) = self.complete_fault(context, fault)? {
                            context = resumed;
                        } else {
                            break;
                        }
                    }
                    Stop::Boundary(ExitKind::Syscall) => {
                        let frame = context.frame();
                        self.mark_sentry_write(
                            context.id(),
                            frame.gpr[8],
                            [
                                frame.gpr[0],
                                frame.gpr[1],
                                frame.gpr[2],
                                frame.gpr[3],
                                frame.gpr[4],
                                frame.gpr[5],
                            ],
                        );
                        Self::execution_park(context.frame_mut())?;
                        context.complete(stop, &self.control)?;
                        break;
                    }
                    Stop::Interrupted => {
                        // 冷取码回退也可被内部通知打断；先确认，再检查权威状态。
                        if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                            match stop {
                                Stop::Fault(fault) => {
                                    if let Some(resumed) = self.complete_fault(context, fault)? {
                                        context = resumed;
                                    } else {
                                        break;
                                    }
                                }
                                Stop::Interrupted => {}
                                Stop::Boundary(kind) => {
                                    return Err(io::Error::other(format!(
                                        "interrupt poll returned boundary: {kind:?}"
                                    )));
                                }
                            }
                        }
                    }
                    Stop::Boundary(ExitKind::UnsupportedInstruction) => {
                        let pc = context.frame().pc;
                        let word = self
                            .space
                            .lock()
                            .expect("hosted address space poisoned")
                            .read_code(pc, 4)?;
                        let error = io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("unimplemented instruction reached at {pc:#x}: {word:02x?}"),
                        );
                        log::error!(
                            "hosted instruction failed before context release: cid={} pc={:#x} error={error}",
                            context.id(),
                            context.frame().pc
                        );
                        return Err(error);
                    }
                    Stop::Boundary(_) => (),
                }
            }
        }
        Ok(())
    }

    /// Some 表示仅完成 ISA 切换并返回原 token；None 表示 Context 已完成。
    fn complete_fault<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        fault: Fault,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        if context.frame().isa() != Isa::A64 {
            if let Some((exit, detail)) = Self::execution_fault_event(&fault) {
                return self.execution_exit(context, ExecutionEvent { exit, detail }, None);
            }
            let control_interrupt = fault.signal() == libc::SIGCHLD && fault.code() == 0;
            if !control_interrupt
                && !matches!(
                    fault.signal(),
                    libc::SIGSEGV | libc::SIGBUS | libc::SIGTRAP | libc::SIGILL | libc::SIGFPE
                )
            {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "x64 native signal cannot return to the caller: pc={:#x} signal={}",
                        context.frame().pc,
                        fault.signal()
                    ),
                ));
            }
            return self.execution_exit(
                context,
                ExecutionEvent {
                    exit: ExecutionExit::Retry,
                    detail: 0,
                },
                Some(fault),
            );
        }
        Self::execution_park(context.frame_mut())?;
        context.complete(Stop::Fault(fault), &self.control)?;
        Ok(None)
    }
}
