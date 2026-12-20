//! 亲和门铃状态机执行端实现：每线程持 `AffineSlot` + `ExecutionPermit` 自旋，
//! 经 `DETACHING_*` 两步安全脱绑，彻底消除 ABA、`full_guest_unmap` 竞态与跨线程 FP 污染。

use super::{DispatchQueue, cpu_yield, ticks};
use crate::{
    ir::ExitKind,
    runtime::{
        Executable, ExecutionPermit, ExecutionThread, Fault, JumpTables, RunControl, Stop, abi::*,
        futex,
    },
    source::Isa,
    state::Frame,
};
use std::{
    io,
    marker::PhantomData,
    mem::ManuallyDrop,
    rc::Rc,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

const AFFINE_SPIN_BATCH: u32 = 64;

enum AffineWake {
    Ret { cid: u32, ret_val: u64 },
    Full { cid: u32, load_fp: bool },
}

/// 绑定一条执行线程的协议消费端与本地 `Frame` 缓存。
pub struct Thread<'q> {
    pub(super) queue: &'q DispatchQueue,
    pub(super) id: u32,
    last_cid: u32,
    collect_epoch: u64,
    affine: Option<AffineSlot<'q>>,
    /// 当前亲和槽正在等待 x64 直通 SYSCALL；`Frame` 保留完整 `Isa::X64` 现场。
    affine_direct_x64: bool,
    pub(super) frame: Frame,
    _not_send: PhantomData<Rc<()>>,
}

struct AffineSlot<'q> {
    queue: &'q DispatchQueue,
    cid: u32,
    thread_id: u32,
    done_state: u32,
    permit: Option<ExecutionPermit<'q>>,
    armed: bool,
}

impl AffineSlot<'_> {
    fn disarm(&mut self) {
        self.armed = false;
        let _ = self.permit.take();
    }

    fn disarm_keep_permit(&mut self, control: &RunControl) {
        self.armed = false;
        if control.is_paused_or_stopping() {
            let _ = self.permit.take();
        }
    }
}

impl Drop for AffineSlot<'_> {
    fn drop(&mut self) {
        if self.armed {
            let slot = self.queue.slot_ptr(self.cid);
            let detach_state = detach_state_for(self.done_state);
            let doorbell = slot_word(slot, CONTEXT_SLOT_DOORBELL_OFFSET);
            let mut cur = doorbell.load(Ordering::Acquire);
            loop {
                let state = cur & DOORBELL_STATE_MASK;
                if state == DOORBELL_UNEXPECTED_DEATH {
                    break;
                }
                if state == self.done_state {
                    match doorbell.compare_exchange_weak(
                        cur,
                        detach_state,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => {
                            let _ = finish_detach(slot, self.thread_id, detach_state);
                            break;
                        }
                        Err(actual) => cur = actual,
                    }
                } else if state == DOORBELL_DETACHING_SYSCALL || state == DOORBELL_DETACHING_FAULT {
                    let _ = finish_detach(slot, self.thread_id, state);
                    break;
                } else {
                    // Sentry 已发 RUN_AFFINE_*，但本线程正在异常退出：标记死亡唤醒 Sentry。
                    let _ = publish_unexpected_death(slot);
                    break;
                }
            }
            self.armed = false;
        }
        let _ = self.permit.take();
    }
}

impl<'q> Thread<'q> {
    pub fn new(queue: &'q DispatchQueue, id: u32) -> Self {
        Self {
            queue,
            id,
            last_cid: INVALID_CONTEXT_ID,
            collect_epoch: 0,
            affine: None,
            affine_direct_x64: false,
            frame: Frame::new(Isa::A64),
            _not_send: PhantomData,
        }
    }

    /// 等待下一个待执行 Context：先尝试亲和自旋直交，超时/暂停/队非空则安全脱绑回落队列。
    pub fn wait(&mut self, control: &'q RunControl) -> io::Result<Option<Context<'_, 'q>>> {
        if control.is_stopping() {
            self.affine = None;
            self.affine_direct_x64 = false;
            return Ok(None);
        }

        if let Some(mut affine) = self.affine.take() {
            let was_direct = std::mem::replace(&mut self.affine_direct_x64, false);
            if let Some(wake) = self.wait_affine(&mut affine, control)? {
                let permit = affine.permit.take();
                return match wake {
                    AffineWake::Ret { cid, ret_val } => {
                        if was_direct {
                            // x64 直通热路径：保留 Isa::X64 Frame，仅更新返回值 RAX。
                            self.frame.exit = 0;
                            self.frame.exit_code = 0;
                            self.frame.ic_count = 0;
                        } else {
                            self.frame.begin_context();
                        }
                        self.frame.gpr[0] = ret_val;
                        Ok(Some(Context {
                            thread: self,
                            id: cid,
                            permit,
                        }))
                    }
                    AffineWake::Full { cid, load_fp } => {
                        self.frame.begin_context();
                        let mut context = Context {
                            thread: self,
                            id: cid,
                            permit,
                        };
                        // x64 直通切到 Full（如 SA_RESTART / 信号）时 Frame.q 仍是 x64 XMM，
                        // 必须强制重载槽中的 A64 FPState（callee_d），防止后续重发污染 D8..D15。
                        context.load_regs(load_fp || was_direct);
                        Ok(Some(context))
                    }
                };
            }
            if was_direct {
                // 脱绑后本线程 Frame.q 仍含 x64 XMM；清 last_cid 防止同线程从队列重领时跳过 load_fp。
                self.last_cid = INVALID_CONTEXT_ID;
            }
        }

        let Some(cid) = self.queue.sleep(control)? else {
            return Ok(None);
        };
        if control.take_collect(&mut self.collect_epoch) {
            self.last_cid = INVALID_CONTEXT_ID;
        }
        let slot = self.queue.slot_ptr(cid);
        slot_word(slot, CONTEXT_SLOT_OWNER_TID_OFFSET).store(self.id, Ordering::SeqCst);
        let flags = slot_word(slot, CONTEXT_SLOT_FLAGS_OFFSET).load(Ordering::Relaxed);
        let last_owner =
            slot_word(slot, CONTEXT_SLOT_LAST_OWNER_TID_OFFSET).load(Ordering::Relaxed);
        let load_fp =
            !(last_owner == self.id && self.last_cid == cid && (flags & FLAG_FP_DIRTY) == 0);
        self.last_cid = cid;
        self.frame.begin_context();
        let mut context = Context {
            thread: self,
            id: cid,
            permit: None,
        };
        context.load_regs(load_fp);
        Ok(Some(context))
    }

    fn wait_affine(
        &self,
        affine: &mut AffineSlot<'q>,
        control: &'q RunControl,
    ) -> io::Result<Option<AffineWake>> {
        let cid = affine.cid;
        let slot = self.queue.slot_ptr(cid);
        let doorbell = slot_word(slot, CONTEXT_SLOT_DOORBELL_OFFSET);
        let detach_state = detach_state_for(affine.done_state);
        let deep_sleep = self.queue.deep_sleep();
        let mut iter = 0u32;
        let mut spin_start: Option<u64> = None;

        loop {
            let cur = doorbell.load(Ordering::Acquire);
            let state = cur & DOORBELL_STATE_MASK;
            match state {
                DOORBELL_RUN_AFFINE_RET => {
                    affine.disarm_keep_permit(control);
                    // SAFETY: Sentry 已在 RUN_AFFINE_RET 之前写入 RetVal。
                    let ret_val = unsafe {
                        slot.add(CONTEXT_SLOT_RET_VAL_OFFSET)
                            .cast::<u64>()
                            .read_volatile()
                    };
                    return Ok(Some(AffineWake::Ret { cid, ret_val }));
                }
                DOORBELL_RUN_AFFINE_FULL => {
                    affine.disarm_keep_permit(control);
                    let flags = slot_word(slot, CONTEXT_SLOT_FLAGS_OFFSET).load(Ordering::Relaxed);
                    return Ok(Some(AffineWake::Full {
                        cid,
                        load_fp: flags & FLAG_FP_DIRTY != 0,
                    }));
                }
                DOORBELL_DETACHING_SYSCALL | DOORBELL_DETACHING_FAULT => {
                    finish_detach(slot, self.id, state)?;
                    affine.disarm();
                    return Ok(None);
                }
                DOORBELL_UNEXPECTED_DEATH => {
                    affine.disarm();
                    return Ok(None);
                }
                s if s == affine.done_state => {
                    let mut should_detach =
                        control.is_paused_or_stopping() || !self.queue.is_empty();
                    if !should_detach && (iter & (AFFINE_SPIN_BATCH - 1)) == AFFINE_SPIN_BATCH - 1 {
                        let now = ticks();
                        let start = *spin_start.get_or_insert(now);
                        if now.wrapping_sub(start) >= deep_sleep {
                            should_detach = true;
                        }
                    }
                    if should_detach {
                        if doorbell
                            .compare_exchange(
                                cur,
                                detach_state,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                        {
                            finish_detach(slot, self.id, detach_state)?;
                            affine.disarm();
                            return Ok(None);
                        }
                        continue;
                    }
                    iter = iter.wrapping_add(1);
                    cpu_yield();
                }
                other => {
                    affine.disarm();
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unexpected affine doorbell state={other} on cid={cid}"),
                    ));
                }
            }
        }
    }
}

/// 独占某个 `ContextSlot` 活期的执行令牌；消耗于 `complete`，异常 Drop 发布死亡。
pub struct Context<'a, 'q> {
    pub(super) thread: &'a mut Thread<'q>,
    id: u32,
    permit: Option<ExecutionPermit<'q>>,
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
            Stop::Interrupted => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid interrupted completion",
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

    pub(super) fn pointer(&self) -> *mut u8 {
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

fn slot_word<'a>(slot: *mut u8, offset: usize) -> &'a AtomicU32 {
    // SAFETY: slot 指向固定协议区有效 64B 对齐的 ContextSlot，offset 来自 wire 布局。
    unsafe { &*slot.add(offset).cast() }
}

fn slot_wide<'a>(slot: *mut u8, offset: usize) -> &'a AtomicU64 {
    // SAFETY: 同上。
    unsafe { &*slot.add(offset).cast() }
}

fn detach_state_for(done_state: u32) -> u32 {
    if done_state == DOORBELL_DONE_SYSCALL_AFFINE {
        DOORBELL_DETACHING_SYSCALL
    } else {
        DOORBELL_DETACHING_FAULT
    }
}

/// 唯一由原 `OwnerTID` 执行的脱绑收尾：写 `LastOwnerTID`、清 `OwnerTID`，
/// 再循环 CAS 完成 `DETACHING_* [| WaitBit] -> DONE_*_DETACHED`。
fn finish_detach(slot: *mut u8, thread_id: u32, detach_state: u32) -> io::Result<()> {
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

fn publish_unexpected_death(slot: *mut u8) -> io::Result<()> {
    let doorbell = slot_word(slot, CONTEXT_SLOT_DOORBELL_OFFSET);
    doorbell.store(DOORBELL_UNEXPECTED_DEATH, Ordering::Release);
    futex::wake(doorbell, i32::MAX as u32, futex::Scope::Shared)?;
    Ok(())
}
