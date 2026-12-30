//! `Context` 活期令牌：执行许可、中断轮询、原生执行入口与完成态门铃发布。
use super::*;

/// 独占某个 `ContextSlot` 活期的执行令牌；消耗于 `complete`，异常 Drop 发布死亡。
pub struct Context<'a, 'q> {
    pub(in super::super) thread: &'a mut Thread<'q>,
    pub(super) id: u32,
    pub(super) permit: Option<ExecutionPermit<'q>>,
}

impl<'a, 'q> Context<'a, 'q> {
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn frame(&self) -> &Frame {
        &self.thread.frame
    }

    pub fn frame_mut(&mut self) -> &mut Frame {
        &mut self.thread.frame
    }

    /// 确保当前 Context 持有 `control` 的执行许可；已有许可且无暂停/停止时直接复用。
    pub(in crate::runtime) fn ensure_permit(
        &mut self,
        control: &'q RunControl,
    ) -> io::Result<bool> {
        if self
            .permit
            .as_ref()
            .is_some_and(|p| p.belongs_to(control) && !control.is_paused_or_stopping())
        {
            return Ok(true);
        }
        self.permit = None;
        let Some(permit) = control.enter()? else {
            return Ok(false);
        };
        self.permit = Some(permit);
        Ok(true)
    }

    #[inline]
    pub(in crate::runtime) fn drop_permit(&mut self) {
        self.permit = None;
    }

    pub fn take_interrupt(&mut self) -> Option<Stop> {
        let interrupt = slot_word(self.pointer(), CONTEXT_SLOT_INTERRUPT_OFFSET);
        // 必须用 SeqCst（ARM64 LDAR）与 OwnerTID 的 STLR 及 Sentry 侧
        // store(Interrupt) -> load(OwnerTID) 配对，防止 +rcpc 下 LDAPR 越界重排。
        if interrupt.load(Ordering::SeqCst) == 0 {
            return None;
        }
        (interrupt.swap(0, Ordering::AcqRel) != 0).then(|| Stop::Fault(Fault::interrupt()))
    }

    /// 原生入场与冷取码失败共用中断确认顺序；内部暂停/停止不消费真实共享中断。
    pub fn poll_interrupt(
        &mut self,
        execution: &mut ExecutionThread,
        control: &RunControl,
    ) -> io::Result<Option<Stop>> {
        execution.acknowledge_interrupt()?;
        if control.is_paused_or_stopping() {
            return Ok(Some(Stop::Interrupted));
        }
        Ok(self.take_interrupt())
    }

    /// # Safety
    /// 与 `ExecutionThread::run` 相同，且调用方在整个调用期间持有该 Code 的 `ExecutionPermit`。
    pub unsafe fn execute(
        &mut self,
        execution: &mut ExecutionThread,
        code: &Executable,
        window_base: u64,
        control: &RunControl,
        tables: Option<&JumpTables>,
    ) -> io::Result<Stop> {
        if let Some(stop) = self.poll_interrupt(execution, control)? {
            return Ok(stop);
        }
        if code.entry() != self.thread.frame.pc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "compiled entry differs from current Context PC",
            ));
        }
        // SAFETY: 由调用方保证产物、窗口与跳转表存活。
        unsafe { execution.execute(code, &mut self.thread.frame, window_base, tables) }
    }

    /// Hosted 内部入口：保留完整的 `NativeOutcome`（含 Soft-MMU 慢路径与别名槽重试）。
    ///
    /// # Safety
    /// 与 [`Self::execute`] 相同，且 `alias_pool` 须为当前地址空间的 `AliasPool` 地址区间。
    pub(in crate::runtime) unsafe fn execute_hosted(
        &mut self,
        execution: &mut ExecutionThread,
        code: &Executable,
        window_base: u64,
        control: &RunControl,
        tables: Option<&JumpTables>,
        alias_pool: Option<std::ops::Range<u64>>,
    ) -> io::Result<crate::runtime::signal::NativeOutcome> {
        if let Some(stop) = self.poll_interrupt(execution, control)? {
            return Ok(crate::runtime::signal::NativeOutcome::Stop(stop));
        }
        if code.entry() != self.thread.frame.pc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "compiled entry differs from current Context PC",
            ));
        }
        // SAFETY: 由调用方保证产物、窗口、跳转表与别名池区间存活。
        unsafe {
            execution.execute_hosted(
                code,
                &mut self.thread.frame,
                window_base,
                tables,
                alias_pool,
                false,
            )
        }
    }

    /// 将当前执行结果回写共享槽；若允许亲和自旋且非阻塞取得 `ExecutionPermit`，
    /// 则进入 `DONE_*_AFFINE` 留槽自旋，否则立即脱绑至 `DONE_*_DETACHED`。
    pub fn complete(self, stop: Stop, control: &'q RunControl) -> io::Result<()> {
        if self.thread.frame.isa() != Isa::A64
            || self.thread.frame.fpcr > u64::from(u32::MAX)
            || self.thread.frame.fpsr > u64::from(u32::MAX)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "invalid A64 completion: isa={:?} fpcr={:#x} fpsr={:#x}",
                    self.thread.frame.isa(),
                    self.thread.frame.fpcr,
                    self.thread.frame.fpsr
                ),
            ));
        }
        let is_syscall = match stop {
            Stop::Boundary(ExitKind::Syscall) => true,
            Stop::Fault(fault) => {
                if fault.signal() == libc::SIGSEGV && fault.syndrome.is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "SIGSEGV requires a known A64 syndrome",
                    ));
                }
                false
            }
            Stop::Boundary(kind) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid boundary completion: {kind:?}"),
                ));
            }
            Stop::Interrupted | Stop::TsoUnaligned => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid completion stop: {stop:?}"),
                ));
            }
        };

        let mut context = ManuallyDrop::new(self);
        match stop {
            Stop::Boundary(ExitKind::Syscall) => context.store_syscall(),
            Stop::Fault(fault) => context.store_fault(fault.info(), fault.syndrome.unwrap_or(0)),
            _ => unreachable!(),
        }
        let _ = context.finish_doorbell(is_syscall, control)?;
        Ok(())
    }

    /// 提交高频 x64 直通 SYSCALL：保留本线程 `Frame` 为 `Isa::X64`，向共享槽写入合成 A64
    /// 现场并进入亲和自旋（或立即脱绑，同时清 `last_cid` 避免同线程重领跳过 `load_fp`）。
    pub fn complete_x64_direct_syscall(
        self,
        a64_nr: u16,
        sp_rec: u64,
        resume_pc: u64,
        control: &'q RunControl,
    ) -> io::Result<()> {
        if self.thread.frame.isa() != Isa::X64
            || self.thread.frame.execution.state.registers == 0
            || self.thread.frame.execution.resume.fpcr > u64::from(u32::MAX)
            || self.thread.frame.execution.resume.fpsr > u64::from(u32::MAX)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid x64 direct syscall completion",
            ));
        }
        let mut context = ManuallyDrop::new(self);
        context.store_x64_direct_syscall(a64_nr, sp_rec, resume_pc);
        if context.finish_doorbell(true, control)? {
            context.thread.affine_direct_x64 = true;
        } else {
            context.thread.affine_direct_x64 = false;
            context.thread.last_cid = INVALID_CONTEXT_ID;
        }
        Ok(())
    }

    /// 完成门铃状态发布：条件允许时进入亲和自旋并返回 `Ok(true)`，
    /// 否则立即脱绑或遇 `UNEXPECTED_DEATH` 并返回 `Ok(false)`。
    fn finish_doorbell(&mut self, is_syscall: bool, control: &'q RunControl) -> io::Result<bool> {
        // 先取出已有许可，防止外层 ManuallyDrop 在早退或错误路径泄漏执行许可。
        let held = self.permit.take();
        let slot = self.pointer();
        let flags = slot_word(slot, CONTEXT_SLOT_FLAGS_OFFSET).load(Ordering::Relaxed);
        let can_affine = self.thread.queue.deep_sleep() != 0
            && !self.thread.queue.fast_path_disabled()
            && self.thread.queue.is_empty();
        let permit = match (can_affine, held) {
            (true, Some(p)) if p.belongs_to(control) && !control.is_paused_or_stopping() => Some(p),
            (true, Some(p)) => {
                let retry = !p.belongs_to(control);
                drop(p);
                retry.then(|| control.try_enter()).flatten()
            }
            (true, None) => control.try_enter(),
            (false, _) => None,
        };
        if let Some(permit) = permit {
            let target = if is_syscall {
                DOORBELL_DONE_SYSCALL_AFFINE
            } else {
                DOORBELL_DONE_FAULT_AFFINE
            };
            if publish_doorbell(slot, target, flags)? {
                self.thread.affine = Some(AffineSlot {
                    queue: self.thread.queue,
                    cid: self.id,
                    thread_id: self.thread.id,
                    done_state: target,
                    permit: Some(permit),
                    armed: true,
                });
                return Ok(true);
            }
            return Ok(false);
        }
        // 立即脱绑路径：未入亲和自旋前先更新 LastOwnerTID 并清除 OwnerTID。
        slot_word(slot, CONTEXT_SLOT_LAST_OWNER_TID_OFFSET)
            .store(self.thread.id, Ordering::Relaxed);
        slot_word(slot, CONTEXT_SLOT_OWNER_TID_OFFSET).store(INVALID_THREAD_ID, Ordering::Release);
        let target = if is_syscall {
            DOORBELL_DONE_SYSCALL_DETACHED
        } else {
            DOORBELL_DONE_FAULT_DETACHED
        };
        let _ = publish_doorbell(slot, target, flags)?;
        Ok(false)
    }

    pub(in super::super) fn pointer(&self) -> *mut u8 {
        self.thread.queue.slot_ptr(self.id)
    }
}

impl Drop for Context<'_, '_> {
    fn drop(&mut self) {
        let slot = self.pointer();
        slot_word(slot, CONTEXT_SLOT_OWNER_TID_OFFSET).store(INVALID_THREAD_ID, Ordering::Release);
        if let Err(error) = publish_unexpected_death(slot) {
            log::error!(
                "failed to wake unexpected-death context: cid={} thread={} errno={:?}: {error}",
                self.id,
                self.thread.id,
                error.raw_os_error(),
            );
        }
    }
}

pub(super) fn slot_word<'a>(slot: *mut u8, offset: usize) -> &'a AtomicU32 {
    // SAFETY: slot 指向固定协议区有效 64B 对齐的 ContextSlot，offset 来自 wire 布局。
    unsafe { &*slot.add(offset).cast() }
}

fn slot_wide<'a>(slot: *mut u8, offset: usize) -> &'a AtomicU64 {
    // SAFETY: 同上。
    unsafe { &*slot.add(offset).cast() }
}

pub(super) fn detach_state_for(done_state: u32) -> u32 {
    if done_state == DOORBELL_DONE_SYSCALL_AFFINE {
        DOORBELL_DETACHING_SYSCALL
    } else {
        DOORBELL_DETACHING_FAULT
    }
}

/// 唯一由原 `OwnerTID` 执行的脱绑收尾：写 `LastOwnerTID`、清 `OwnerTID`，
/// 再循环 CAS 完成 `DETACHING_* [| WaitBit] -> DONE_*_DETACHED`。
pub(super) fn finish_detach(slot: *mut u8, thread_id: u32, detach_state: u32) -> io::Result<()> {
    slot_word(slot, CONTEXT_SLOT_LAST_OWNER_TID_OFFSET).store(thread_id, Ordering::Relaxed);
    slot_word(slot, CONTEXT_SLOT_OWNER_TID_OFFSET).store(INVALID_THREAD_ID, Ordering::Release);
    let target = if detach_state == DOORBELL_DETACHING_SYSCALL {
        DOORBELL_DONE_SYSCALL_DETACHED
    } else {
        DOORBELL_DONE_FAULT_DETACHED
    };
    let doorbell = slot_word(slot, CONTEXT_SLOT_DOORBELL_OFFSET);
    let mut cur = doorbell.load(Ordering::Acquire);
    loop {
        let state = cur & DOORBELL_STATE_MASK;
        if state == DOORBELL_UNEXPECTED_DEATH {
            return Ok(());
        }
        if state != detach_state {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unexpected doorbell state during detach: cur={cur:#x} want={detach_state}"
                ),
            ));
        }
        match doorbell.compare_exchange_weak(cur, target, Ordering::AcqRel, Ordering::Acquire) {
            Ok(prev) => {
                if prev & DOORBELL_WAIT_BIT != 0 {
                    futex::wake(doorbell, 1, futex::Scope::Shared)?;
                }
                return Ok(());
            }
            Err(actual) => cur = actual,
        }
    }
}

/// 至多 2 轮的完成态发布：仅在采样轮或 Sentry 已置 `WaitBit` 时写 `DoneTicks`，
/// 绝不覆盖 `UNEXPECTED_DEATH`；返回 `false` 表示已遇 `UNEXPECTED_DEATH`。
fn publish_doorbell(slot: *mut u8, target: u32, flags: u32) -> io::Result<bool> {
    let doorbell = slot_word(slot, CONTEXT_SLOT_DOORBELL_OFFSET);
    let mut wrote_ticks = if flags & FLAG_SAMPLE_TICKS != 0 {
        slot_wide(slot, CONTEXT_SLOT_DONE_TICKS_OFFSET).store(ticks(), Ordering::Relaxed);
        true
    } else {
        false
    };
    let mut cur = doorbell.load(Ordering::Acquire);
    loop {
        if cur & DOORBELL_STATE_MASK == DOORBELL_UNEXPECTED_DEATH {
            return Ok(false);
        }
        if cur & DOORBELL_WAIT_BIT != 0 && !wrote_ticks {
            slot_wide(slot, CONTEXT_SLOT_DONE_TICKS_OFFSET).store(ticks(), Ordering::Relaxed);
            wrote_ticks = true;
        }
        match doorbell.compare_exchange_weak(cur, target, Ordering::AcqRel, Ordering::Acquire) {
            Ok(prev) => {
                if prev & DOORBELL_WAIT_BIT != 0 {
                    futex::wake(doorbell, 1, futex::Scope::Shared)?;
                }
                return Ok(true);
            }
            Err(actual) => cur = actual,
        }
    }
}

pub(super) fn publish_unexpected_death(slot: *mut u8) -> io::Result<()> {
    let doorbell = slot_word(slot, CONTEXT_SLOT_DOORBELL_OFFSET);
    doorbell.store(DOORBELL_UNEXPECTED_DEATH, Ordering::Release);
    futex::wake(doorbell, i32::MAX as u32, futex::Scope::Shared)?;
    Ok(())
}
