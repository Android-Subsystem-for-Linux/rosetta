mod soft_mmu;

use super::source::Entry;
use super::*;
use crate::{
    ir::ExitKind,
    runtime::{
        Executable, ExecutionThread, Fault, JumpTables, Stop,
        memory::AliasResolution,
        protocol::{Context, Thread},
        signal::{NativeOutcome, SoftMmuTrapKind},
    },
    source::Isa,
    state::Frame,
};
use asl_abi_shim::{ExecutionEvent, ExecutionExit};

enum StepOutcome {
    Stopping,
    Continue,
    Stopped(Stop),
}

enum X64Stop<'a, 'q> {
    Continue(Context<'a, 'q>),
    Done,
    Unhandled(Context<'a, 'q>),
}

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
            let Some(context) = self.resume_writeback(context)? else {
                continue;
            };
            if !self.run_context(context, execution)? {
                return Ok(());
            }
        }
        Ok(())
    }

    fn run_context<'q>(
        &'q self,
        mut context: Context<'_, 'q>,
        execution: &mut ExecutionThread,
    ) -> io::Result<bool> {
        // 写故障后待重试 store 写入的页；见 [`State::entry`]。
        let mut written = None;
        loop {
            let stop = match self.execute_step(&mut context, execution, &mut written)? {
                StepOutcome::Stopping => return Ok(false),
                StepOutcome::Continue => continue,
                StepOutcome::Stopped(stop) => stop,
            };
            if context.frame().ic_count != 0 {
                // `invalidate_lines` 内部会重新申请执行许可；先退还当前许可防止与 suspend 死锁。
                context.drop_permit();
                self.flush_pending_ic(&mut context)?;
            }
            if context.frame().isa().is_x86_family() {
                match self.handle_x64_stop(context, stop, &mut written)? {
                    X64Stop::Continue(resumed) => {
                        context = resumed;
                        continue;
                    }
                    X64Stop::Done => return Ok(true),
                    X64Stop::Unhandled(unhandled) => context = unhandled,
                }
            }
            let Some(resumed) = self.handle_stop(context, execution, stop, &mut written)? else {
                return Ok(true);
            };
            context = resumed;
        }
    }

    fn execute_step<'q>(
        &'q self,
        context: &mut Context<'_, 'q>,
        execution: &mut ExecutionThread,
        written: &mut Option<u64>,
    ) -> io::Result<StepOutcome> {
        if !context.ensure_permit(&self.control)? {
            return Ok(StepOutcome::Stopping);
        }
        let pc = context.frame().pc;
        let isa = context.frame().isa();
        // 热路径：持执行许可直接借用跳转表准入产物，省去 4 次原子 Arc 引用计数操作；
        // 保留 source.rs 的写重试与 A64 对齐前置守卫。
        let outcome = if written.is_none()
            && !(isa == Isa::A64 && !pc.is_multiple_of(4))
            // SAFETY: 整个借用期 `context` 持续持 `ExecutionPermit`，产物不被回收。
            && let Some(code) = unsafe { self.admissions.get_ref(isa, pc) }
        {
            // SAFETY: 当前持有 `ExecutionPermit` 且 `code` 来自本进程活跃跳转表，窗口与控制源存活。
            unsafe {
                self.execute_code(
                    context,
                    execution,
                    code,
                    self.window_base,
                    self.admissions.tables(),
                )
            }?
        } else {
            let entry = self.entry(execution, pc, isa, *written);
            if let Ok(Entry::Code(..)) = entry {
                *written = None;
            }
            match entry {
                Ok(entry @ (Entry::Retry | Entry::Full(_))) => {
                    let Some(stop) = context.poll_interrupt(execution, &self.control)? else {
                        context.drop_permit();
                        if let Entry::Full(epoch) = entry {
                            self.flush_code(epoch)?;
                        }
                        return Ok(StepOutcome::Continue);
                    };
                    NativeOutcome::Stop(stop)
                }
                Ok(Entry::WatchSuspend(ranges)) => {
                    if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                        NativeOutcome::Stop(stop)
                    } else {
                        context.drop_permit();
                        let pause = self.control.suspend(|| self.notify())?;
                        let mut space = self.space.lock().expect("hosted address space poisoned");
                        for range in ranges {
                            space.watch_code(range)?;
                        }
                        drop(space);
                        pause.resume()?;
                        return Ok(StepOutcome::Continue);
                    }
                }
                Ok(Entry::EvictAliasPool) => {
                    if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                        NativeOutcome::Stop(stop)
                    } else {
                        context.drop_permit();
                        self.evict_alias_pool_suspended()?;
                        return Ok(StepOutcome::Continue);
                    }
                }
                Ok(Entry::EnableAtomicSync) => {
                    if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                        NativeOutcome::Stop(stop)
                    } else {
                        context.drop_permit();
                        let pause = self.control.suspend(|| self.notify())?;
                        crate::runtime::atomic_sync::enable();
                        pause.resume()?;
                        return Ok(StepOutcome::Continue);
                    }
                }
                Ok(Entry::Code(code, base, tables)) => {
                    // SAFETY: 当前持有 `ExecutionPermit` 且 `code`/`tables` 在本次调用期间存活。
                    unsafe { self.execute_code(context, execution, &code, base, &tables) }?
                }
                Ok(Entry::Event(stop)) => NativeOutcome::Stop(
                    context
                        .poll_interrupt(execution, &self.control)?
                        .unwrap_or(stop),
                ),
                Err(error) => {
                    let Some(stop) = context.poll_interrupt(execution, &self.control)? else {
                        log::error!(
                            "hosted source failed before context release: cid={} pc={:#x} syscall={} error={error:?}",
                            context.id(),
                            context.frame().pc,
                            context.frame().gpr[8]
                        );
                        return Err(error);
                    };
                    NativeOutcome::Stop(stop)
                }
            }
        };
        self.resolve_native_outcome(context, execution, outcome, written)
    }

    fn prepare_native_frame(&self, frame: &mut Frame) {
        frame.window_size = self.window_size;
        frame.page_table = self.page_table_base;
        frame.syscall_map = self.syscall_map.as_ptr() as u64;
        frame.x64_features = Arc::as_ptr(&self.x64_features) as u64;
        frame.allowed_isa = self.execution_isa.load(Ordering::Acquire);
        frame.native_code_bitmap = self.native_code_bitmap.load(Ordering::Acquire);
        frame.native_code_va_limit = self.native_code_va_limit.load(Ordering::Acquire);
    }

    /// # Safety
    /// 调用方当前持有 `ExecutionPermit`，且 `code`、`tables` 与 `base` 窗口在调用期间保持存活。
    unsafe fn execute_code(
        &self,
        context: &mut Context<'_, '_>,
        execution: &mut ExecutionThread,
        code: &Executable,
        base: u64,
        tables: &JumpTables,
    ) -> io::Result<NativeOutcome> {
        self.prepare_native_frame(context.frame_mut());
        // SAFETY: 沿用 `execute_code` 前提。
        unsafe {
            context.execute_hosted(
                execution,
                code,
                base,
                &self.control,
                Some(tables),
                self.alias_pool_range.clone(),
            )
        }
        .inspect_err(|error| {
            log::error!(
                "hosted execution failed before context release: cid={} pc={:#x} syscall={} error={error:?}",
                context.id(),
                context.frame().pc,
                context.frame().gpr[8]
            );
        })
    }

    /// 任何返回 Rust 的出口都先交付本次原生调用暂存的 IC 行。
    fn flush_pending_ic(&self, context: &mut Context<'_, '_>) -> io::Result<()> {
        let pending = (context.frame().ic_count as usize).min(Frame::IC_LINES);
        if pending != 0 {
            let mut lines = [0u64; Frame::IC_LINES];
            lines[..pending].copy_from_slice(&context.frame().ic_lines[..pending]);
            context.frame_mut().ic_count = 0;
            self.invalidate_lines(&lines[..pending])?;
        }
        Ok(())
    }

    fn handle_x64_stop<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        stop: Stop,
        written: &mut Option<u64>,
    ) -> io::Result<X64Stop<'a, 'q>> {
        if stop == Stop::Boundary(ExitKind::Syscall)
            && let Some(a64_nr) = self.direct_syscall_target(context.frame())
            && let Some((sp_rec, resume_pc)) = self.prepare_x64_direct_syscall(&mut context)?
        {
            let gpr = context.frame().gpr;
            self.mark_sentry_write(
                context.id(),
                u64::from(a64_nr),
                [gpr[7], gpr[6], gpr[2], gpr[10], gpr[8], gpr[9]],
            );
            context.complete_x64_direct_syscall(a64_nr, sp_rec, resume_pc, &self.control)?;
            return Ok(X64Stop::Done);
        }
        if stop == Stop::Boundary(ExitKind::ExecutionBridgeCall)
            && context.frame().isa() == Isa::X64
        {
            return Ok(self
                .handle_x64_bridge_call(context)?
                .map_or(X64Stop::Done, X64Stop::Continue));
        }
        if stop == Stop::Boundary(ExitKind::ExecutionCallbackReturn)
            && context.frame().isa() == Isa::X64
        {
            let detail = context.frame().gpr[0];
            return Ok(self
                .execution_exit(
                    context,
                    ExecutionEvent {
                        exit: ExecutionExit::Returned,
                        detail,
                    },
                    None,
                )?
                .map_or(X64Stop::Done, X64Stop::Continue));
        }
        if stop == Stop::Boundary(ExitKind::ExecutionNativeTarget)
            && context.frame().isa() == Isa::X64
        {
            let detail = context.frame().pc;
            return Ok(self
                .execution_exit(
                    context,
                    ExecutionEvent {
                        exit: ExecutionExit::NativeTarget,
                        detail,
                    },
                    None,
                )?
                .map_or(X64Stop::Done, X64Stop::Continue));
        }
        if stop == Stop::Boundary(ExitKind::ExecutionNativeTrampoline)
            && context.frame().isa() == Isa::X64
        {
            return Ok(self
                .handle_x64_native_trampoline(context, written)?
                .map_or(X64Stop::Done, X64Stop::Continue));
        }
        if let Some(event) = Self::execution_boundary(stop) {
            return Ok(self
                .execution_exit(context, event, None)?
                .map_or(X64Stop::Done, X64Stop::Continue));
        }
        Ok(X64Stop::Unhandled(context))
    }

    fn handle_stop<'a, 'q>(
        &'q self,
        mut context: Context<'a, 'q>,
        execution: &mut ExecutionThread,
        stop: Stop,
        written: &mut Option<u64>,
    ) -> io::Result<Option<Context<'a, 'q>>> {
        match stop {
            Stop::Boundary(
                kind @ (ExitKind::ExecutionEnter
                | ExitKind::ExecutionReturn
                | ExitKind::ExecutionSyscallResume
                | ExitKind::ExecutionCall
                | ExitKind::ExecutionEnterPacked),
            ) => {
                if let Some(fault) = self.execution_transition(&mut context, kind)? {
                    let fault = self.execution_park(&mut context)?.unwrap_or(fault);
                    context.complete(Stop::Fault(fault), &self.control)?;
                    return Ok(None);
                }
                Ok(Some(context))
            }
            Stop::Boundary(ExitKind::ExecutionSyscallRestart) => {
                self.complete_syscall(context, true)?;
                Ok(None)
            }
            Stop::Fault(fault) => {
                if let Some(page) = self.code_write(&fault)? {
                    *written = Some(page);
                    return Ok(Some(context));
                }
                self.complete_fault(context, fault)
            }
            Stop::Boundary(ExitKind::Syscall) => {
                self.complete_syscall(context, false)?;
                Ok(None)
            }
            Stop::Interrupted => {
                if self.control.is_paused_or_stopping() {
                    context.drop_permit();
                }
                // 冷取码回退也可被内部通知打断；先确认，再检查权威状态。
                if let Some(stop) = context.poll_interrupt(execution, &self.control)? {
                    match stop {
                        Stop::Fault(fault) => return self.complete_fault(context, fault),
                        Stop::Interrupted => {}
                        other => {
                            return Err(io::Error::other(format!(
                                "interrupt poll returned unexpected stop: {other:?}"
                            )));
                        }
                    }
                }
                Ok(Some(context))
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
                Err(error)
            }
            Stop::Boundary(_) => Ok(Some(context)),
            Stop::TsoUnaligned => Err(io::Error::other(
                "unexpected TsoUnaligned stop in hosted loop",
            )),
        }
    }

    fn complete_syscall<'q>(
        &'q self,
        mut context: Context<'_, 'q>,
        advance_pc: bool,
    ) -> io::Result<()> {
        let cid = context.id();
        if let Some(fault) = self.execution_park(&mut context)? {
            context.complete(Stop::Fault(fault), &self.control)?;
            return Ok(());
        }
        let frame = context.frame_mut();
        if advance_pc {
            frame.pc = frame.pc.wrapping_add(4);
        }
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
        context.complete(Stop::Boundary(ExitKind::Syscall), &self.control)
    }

    /// Some 表示仅完成 ISA 切换并返回原 token；None 表示 Context 已完成。
    pub(super) fn complete_fault<'a, 'q>(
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
        let fault = self.execution_park(&mut context)?.unwrap_or(fault);
        context.complete(Stop::Fault(fault), &self.control)?;
        Ok(None)
    }
}
