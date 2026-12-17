//! 进程内的执行许可与映射暂停；不复制或修改共享 asl 协议状态。
mod suspension;

use std::{
    io,
    marker::PhantomData,
    sync::{
        Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

pub use suspension::Suspension;

const STOP: u32 = 1;
const PAUSE: u32 = 2;
const SLOT_COUNT: usize = 256;

static THREAD_SLOTS: [AtomicU32; SLOT_COUNT] = [const { AtomicU32::new(0) }; SLOT_COUNT];

#[repr(align(64))]
struct CacheAligned<T>(T);

#[repr(align(64))]
struct ReaderSlot(AtomicU32);

const _: () = {
    assert!(size_of::<ReaderSlot>() == 64);
    assert!(align_of::<ReaderSlot>() == 64);
    assert!(align_of::<CacheAligned<AtomicU32>>() == 64);
};

struct ThreadSlot(Option<usize>);

impl ThreadSlot {
    fn acquire() -> Self {
        for (index, allocated) in THREAD_SLOTS.iter().enumerate() {
            if allocated
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Self(Some(index));
            }
        }
        Self(None)
    }
}

impl Drop for ThreadSlot {
    fn drop(&mut self) {
        if let Some(index) = self.0 {
            THREAD_SLOTS[index].store(0, Ordering::Release);
        }
    }
}

thread_local! {
    static THREAD_SLOT: ThreadSlot = ThreadSlot::acquire();
}

#[inline]
fn current_thread_slot() -> Option<usize> {
    THREAD_SLOT.try_with(|slot| slot.0).ok().flatten()
}

pub struct RunControl {
    command: CacheAligned<AtomicU32>,
    /// 代码区回收后递增，通知执行线程各自回收其 mimalloc 线程堆与冷恢复缓存。
    collect_epoch: AtomicU64,
    high_water: AtomicU32,
    slots: Box<[ReaderSlot; SLOT_COUNT]>,
    overflow: ReaderSlot,
    edit: Mutex<()>,
}

impl Default for RunControl {
    fn default() -> Self {
        let slots = (0..SLOT_COUNT)
            .map(|_| ReaderSlot(AtomicU32::new(0)))
            .collect::<Vec<_>>()
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact slot count"));
        Self {
            command: CacheAligned(AtomicU32::new(0)),
            collect_epoch: AtomicU64::new(0),
            high_water: AtomicU32::new(0),
            slots,
            overflow: ReaderSlot(AtomicU32::new(0)),
            edit: Mutex::new(()),
        }
    }
}

/// 执行线程持有期间，映射编辑者不能取得唯一写许可。
pub struct ExecutionPermit<'a> {
    control: &'a RunControl,
    slot_index: Option<usize>,
    _not_send: PhantomData<*const ()>,
}

impl ExecutionPermit<'_> {
    #[inline]
    pub(in crate::runtime) fn belongs_to(&self, control: &RunControl) -> bool {
        std::ptr::eq(self.control, control)
    }
}

impl Drop for ExecutionPermit<'_> {
    fn drop(&mut self) {
        self.control.release_slot(self.slot_index);
    }
}

impl RunControl {
    pub fn is_stopping(&self) -> bool {
        self.command.0.load(Ordering::Acquire) & STOP != 0
    }

    pub fn is_paused_or_stopping(&self) -> bool {
        self.command.0.load(Ordering::Acquire) != 0
    }

    pub(in crate::runtime) fn request_collect(&self) {
        self.collect_epoch.fetch_add(1, Ordering::Release);
    }

    pub(in crate::runtime) fn take_collect(&self, seen: &mut u64) -> bool {
        let current = self.collect_epoch.load(Ordering::Acquire);
        if current != *seen {
            *seen = current;
            true
        } else {
            false
        }
    }

    /// STOP 永不复位；同时唤醒暂停等待者，不能依赖下一次恢复。
    /// 运行中线程及共享协议等待点的通知由持有者负责，本对象不保存唤醒端。
    pub fn request_stop(&self) -> io::Result<()> {
        self.command.0.fetch_or(STOP, Ordering::SeqCst);
        self.wake()
    }

    /// 暂停结束后取得读许可，停止返回 None；许可覆盖实际取码与执行活期。
    /// Context 入场仍须在确认原生通知后重验本地命令，不能只依赖此处检查。
    pub fn enter(&self) -> io::Result<Option<ExecutionPermit<'_>>> {
        let slot_index = current_thread_slot();
        self.register_high_water(slot_index);
        loop {
            let command = self.command.0.load(Ordering::Acquire);
            if command & STOP != 0 {
                return Ok(None);
            }
            if command & PAUSE != 0 {
                self.wait(command)?;
                continue;
            }
            self.acquire_slot(slot_index);
            // 必须用 SeqCst（ARM64 LDAR）与 suspend 的 fetch_or(PAUSE, SeqCst) 配对，
            // 防止 ARMv8.3 +rcpc 将 Acquire 降为 LDAPR 越过上方槽位 STLR。
            if self.command.0.load(Ordering::SeqCst) == 0 {
                return Ok(Some(ExecutionPermit {
                    control: self,
                    slot_index,
                    _not_send: PhantomData,
                }));
            }
            self.release_slot(slot_index);
        }
    }

    /// 非阻塞尝试取得执行许可；若已请求暂停/停止或映射编辑者正持有写锁则返回 None。
    /// 供亲和门铃在发布 DONE_*_AFFINE 前占位，保证 `suspend()` 排空所有亲和自旋与脱绑。
    pub fn try_enter(&self) -> Option<ExecutionPermit<'_>> {
        if self.command.0.load(Ordering::Acquire) != 0 {
            return None;
        }
        let slot_index = current_thread_slot();
        self.register_high_water(slot_index);
        self.acquire_slot(slot_index);
        if self.command.0.load(Ordering::SeqCst) == 0 {
            Some(ExecutionPermit {
                control: self,
                slot_index,
                _not_send: PhantomData,
            })
        } else {
            self.release_slot(slot_index);
            None
        }
    }

    #[cfg(test)]
    pub(in crate::runtime) fn word(&self) -> &AtomicU32 {
        &self.command.0
    }

    #[inline]
    fn register_high_water(&self, slot_index: Option<usize>) {
        if let Some(index) = slot_index {
            let needed = index as u32 + 1;
            if self.high_water.load(Ordering::Acquire) < needed {
                self.high_water.fetch_max(needed, Ordering::SeqCst);
            }
        }
    }

    #[inline]
    fn acquire_slot(&self, slot_index: Option<usize>) {
        if let Some(index) = slot_index {
            let word = &self.slots[index].0;
            let next = word
                .load(Ordering::Relaxed)
                .checked_add(1)
                .expect("execution permit depth overflow");
            word.store(next, Ordering::SeqCst);
        } else {
            self.overflow.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[inline]
    fn release_slot(&self, slot_index: Option<usize>) {
        let word = if let Some(index) = slot_index {
            let word = &self.slots[index].0;
            let next = word.load(Ordering::Relaxed) - 1;
            word.store(next, Ordering::SeqCst);
            if next != 0 {
                return;
            }
            word
        } else {
            if self.overflow.0.fetch_sub(1, Ordering::SeqCst) != 1 {
                return;
            }
            &self.overflow.0
        };
        if self.command.0.load(Ordering::SeqCst) & PAUSE != 0
            && let Err(error) =
                super::futex::wake(word, i32::MAX as u32, super::futex::Scope::Private)
        {
            log::error!("failed to wake suspension waiter: {error}");
            std::process::abort();
        }
    }

    pub(super) fn drain_readers(&self) -> io::Result<()> {
        let count = self.high_water.load(Ordering::SeqCst) as usize;
        for slot in &self.slots[..count] {
            Self::wait_zero(&slot.0)?;
        }
        Self::wait_zero(&self.overflow.0)
    }

    fn wait_zero(word: &AtomicU32) -> io::Result<()> {
        loop {
            let active = word.load(Ordering::SeqCst);
            if active == 0 {
                return Ok(());
            }
            super::futex::wait(word, active, super::futex::Scope::Private)?;
        }
    }

    fn wait(&self, expected: u32) -> io::Result<()> {
        super::futex::wait(&self.command.0, expected, super::futex::Scope::Private)
    }

    fn wake(&self) -> io::Result<()> {
        super::futex::wake(
            &self.command.0,
            i32::MAX as u32,
            super::futex::Scope::Private,
        )?;
        Ok(())
    }

    fn clear_pause(&self) -> io::Result<()> {
        self.command.0.fetch_and(!PAUSE, Ordering::SeqCst);
        self.wake()
    }
}

#[cfg(test)]
mod tests;
