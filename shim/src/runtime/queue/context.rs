//! ring CAS 后的唯一现场所有者；完成消耗 token，发布后不再触碰 payload。

mod execute;
mod payload;

use super::{Thread, ticks};
use crate::{
    ir::ExitKind,
    runtime::{Fault, Stop, abi::*, signal::SignalInfo},
    source::Isa,
    state::Frame,
};
use std::{
    io,
    mem::ManuallyDrop,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

pub struct Context<'a, 'q> {
    thread: &'a mut Thread<'q>,
    id: u32,
}

impl<'a, 'q> Context<'a, 'q> {
    /// 调用方已独占取得合法 CID，发布 Msg.Context / ThreadID / AckedTime，
    /// 并保证本 token 存活时共享区域、其 payload 及线程 ID 的唯一归属。
    pub(super) unsafe fn from_slot(thread: &'a mut Thread<'q>, id: u32) -> Self {
        thread.frame.begin_context();
        let mut context = Self { thread, id };
        context.load();
        context
    }

    pub fn id(&self) -> u32 {
        self.id
    }
    pub fn frame(&self) -> &Frame {
        &self.thread.frame
    }
    pub fn frame_mut(&mut self) -> &mut Frame {
        &mut self.thread.frame
    }
    pub fn take_interrupt(&mut self) -> Option<Stop> {
        (self
            .word(THREAD_CONTEXT_INTERRUPT_OFFSET)
            .swap(0, Ordering::AcqRel)
            != 0)
            .then(|| Stop::Fault(Fault::interrupt()))
    }

    pub fn complete(self, stop: Stop) -> io::Result<()> {
        // 失败仍由 self 的 Drop 发布 UnexpectedDeath；只有验证成功后才禁用
        // Drop，防止已发布合法事件又被第二次覆盖为死亡。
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
        let (state, info, syndrome) = match stop {
            Stop::Boundary(ExitKind::Syscall) => (
                SYSMSG__CONTEXT_STATE_SYSCALL_TRAP,
                SignalInfo::syscall(self.thread.frame.gpr[8], self.thread.frame.pc),
                0,
            ),
            Stop::Fault(fault) => {
                // Go 用 ESR 区分取指/读/写；缺席不能被伪装成真实零值。
                if fault.signal() == libc::SIGSEGV && fault.syndrome.is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "SIGSEGV requires a known A64 syndrome",
                    ));
                }
                (
                    SYSMSG__CONTEXT_STATE_FAULT,
                    *fault.info(),
                    fault.syndrome.unwrap_or(0),
                )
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
        let context = ManuallyDrop::new(self);
        context.store(&info, syndrome);
        context.publish(state)
    }

    fn pointer(&self) -> *mut u8 {
        unsafe {
            self.thread
                .queue
                .contexts
                .as_ptr()
                .add(self.id as usize * SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT)
        }
    }
    fn word(&self, offset: usize) -> &AtomicU32 {
        unsafe { AtomicU32::from_ptr(self.pointer().add(offset).cast()) }
    }
    fn wide(&self, offset: usize) -> &AtomicU64 {
        unsafe { AtomicU64::from_ptr(self.pointer().add(offset).cast()) }
    }

    fn publish(&self, state: u32) -> io::Result<()> {
        self.thread
            .queue
            .word(CONTEXT_QUEUE_NUM_ACTIVE_CONTEXTS_OFFSET)
            .fetch_sub(1, Ordering::AcqRel);
        self.word(THREAD_CONTEXT_LAST_THREAD_ID_OFFSET)
            .store(self.thread.id, Ordering::Release);
        self.wide(THREAD_CONTEXT_STATE_CHANGED_TIME_OFFSET)
            .store(ticks(), Ordering::Release);
        let state_word = self.word(THREAD_CONTEXT_STATE_OFFSET);
        state_word.store(state, Ordering::Release);
        // State 后仅访问协议原子字。Sentry 可立即重排同一 CID；新的执行者
        // 若已认领，不能被旧执行者的迟到 invalid-store 覆盖。id 生命周期
        // 唯一，且本 token 独占借用 Thread，同一 id 不可能在这里重入。
        let _ = self.word(THREAD_CONTEXT_THREAD_ID_OFFSET).compare_exchange(
            self.thread.id,
            SYSTRAP_INVALID_THREAD_ID,
            Ordering::Release,
            Ordering::Relaxed,
        );
        if self
            .word(THREAD_CONTEXT_SENTRY_FAST_PATH_OFFSET)
            .load(Ordering::Acquire)
            == 0
        {
            let result = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    state_word.as_ptr(),
                    libc::FUTEX_WAKE,
                    1,
                    0,
                    0,
                    0,
                )
            };
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

impl Drop for Context<'_, '_> {
    fn drop(&mut self) {
        // 不导出可能只执行到一半的 Frame，不伪造成功返回。让 Go 的既有
        // UnexpectedDeath 分支报错；映射和线程的实际退出仍由外层负责。
        if let Err(error) = self.publish(SYSMSG__CONTEXT_STATE_UNEXPECTED_DEATH) {
            log::error!(
                "failed to wake unexpected-death context: context={} thread={} errno={:?}: {error}; state is published but executor shutdown is still required",
                self.id,
                self.thread.id,
                error.raw_os_error(),
            );
        }
    }
}
