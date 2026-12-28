//! 亲和门铃状态机执行端实现：每线程持 `AffineSlot` + `ExecutionPermit` 自旋，
//! 经 `DETACHING_*` 两步安全脱绑，彻底消除 ABA、`full_guest_unmap` 竞态与跨线程 FP 污染。

mod context;

pub use context::Context;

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
use context::{detach_state_for, finish_detach, publish_unexpected_death, slot_word};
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
