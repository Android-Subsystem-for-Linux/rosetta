use super::source::Entry;
use super::*;
use crate::{
    ir::ExitKind,
    runtime::{
        ExecutionThread, Fault, Stop,
        gate::Gate,
        queue::{Context, Thread},
    },
    source::Isa,
    state::Frame,
};

impl State {
    pub(in super::super) fn run(
        &self,
        thread: &mut Thread<'_>,
        execution: &mut ExecutionThread,
    ) -> io::Result<()> {
        // 上一次交给 Sentry 的 syscall 可能经 Sentry 自己的映射写入 guest 缓冲。
        let mut sentry_wrote = false;
        while let Some(mut context) = thread.wait(&self.control)? {
            if std::mem::take(&mut sentry_wrote) {
                self.sentry_writes()?;
            }
            // 写故障后待重试 store 写入的页；见 [`State::entry`]。
            let mut written = None;
            loop {
                let Some(permit) = self.control.enter()? else {
                    return Ok(());
                };
                let entry = self.entry(
                    execution,
                    context.frame().pc,
                    context.frame().isa(),
                    Gate::options(context.frame()),
                    written,
                );
                if let Ok(Entry::Code(..)) = entry {
                    written = None;
                }
                let stop = match entry {
                    Ok(entry @ (Entry::Retry | Entry::Full)) => {
                        match context.poll_interrupt(execution, &self.control)? {
                            Some(stop) => stop,
                            None => {
                                drop(permit);
                                if let Entry::Full = entry {
                                    self.flush_code()?;
                                }
                                continue;
                            }
                        }
                    }
                    Ok(Entry::Code(code, base, tables)) => {
                        context.frame_mut().window_size = self.window_size;
                        unsafe { context.execute(execution, &code, base, &self.control, Some(&tables)) }
                            .inspect_err(|error| log::error!("hosted execution failed before context release: cid={} pc={:#x} syscall={} error={error:?}", context.id(), context.frame().pc, context.frame().gpr[8]))?
                    }
                    Ok(Entry::Event(stop)) => context
                        .poll_interrupt(execution, &self.control)?
                        .unwrap_or(stop),
                    Err(error) => match context.poll_interrupt(execution, &self.control)? {
                        Some(stop) => stop,
                        None => {
                            log::error!(
                                "hosted source failed before context release: cid={} pc={:#x} syscall={} error={error:?}",
                                context.id(),
                                context.frame().pc,
                                context.frame().gpr[8]
                            );
                            return Err(error);
                        }
                    },
                };
                drop(permit);
                // 任何返回 Rust 的出口都先交付本次原生调用暂存的 IC 行。
                let pending = (context.frame().ic_count as usize).min(Frame::IC_LINES);
                if pending != 0 {
                    let lines = context.frame().ic_lines[..pending].to_vec();
                    context.frame_mut().ic_count = 0;
                    self.invalidate_lines(&lines)?;
                }
                match stop {
                    Stop::Boundary(ExitKind::X64Interrupt { vector, length })
                        if context.frame().isa() == Isa::X64 =>
                    {
                        self.xta64_return(
                            context.frame_mut(),
                            crate::xta64::Xta64Event {
                                exit: crate::xta64::Xta64Exit::Interrupt,
                                detail: u64::from(vector) | (u64::from(length) << 8),
                            },
                        )?;
                    }
                    Stop::Boundary(ExitKind::Syscall) if context.frame().isa() == Isa::X64 => {
                        self.xta64_syscall(context.frame_mut())?;
                    }
                    Stop::Boundary(kind @ (ExitKind::Xta64Enter | ExitKind::Xta64Return)) => {
                        self.xta64_transition(context.frame_mut(), kind)?;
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
                        sentry_wrote = Self::writes_user_buffers(context.frame().gpr[8]);
                        self.xta64_park(context.frame_mut())?;
                        context.complete(stop)?;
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
                        if context.frame().isa() == Isa::X64 && context.frame().xta64 != 0 {
                            self.xta64_return(
                                context.frame_mut(),
                                crate::xta64::Xta64Event {
                                    exit: crate::xta64::Xta64Exit::Unsupported,
                                    detail: 0,
                                },
                            )?;
                            continue;
                        }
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
        &self,
        mut context: Context<'a, 'q>,
        fault: Fault,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        if context.frame().isa() != Isa::A64 {
            if let Some(event) = Self::xta64_fault_event(&fault) {
                self.xta64_return(context.frame_mut(), event)?;
                return Ok(Some(context));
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
                        "x64 native signal cannot enter gate: pc={:#x} signal={}",
                        context.frame().pc,
                        fault.signal()
                    ),
                ));
            }
            self.xta64_return(
                context.frame_mut(),
                crate::xta64::Xta64Event {
                    exit: crate::xta64::Xta64Exit::Retry,
                    detail: 0,
                },
            )?;
        }
        self.xta64_park(context.frame_mut())?;
        context.complete(Stop::Fault(fault))?;
        Ok(None)
    }
}
