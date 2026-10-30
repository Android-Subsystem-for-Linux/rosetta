//! 当前调用的 native 门；控制字指针只借用到宿主现场恢复完成。
use super::*;
use crate::{
    runtime::{NativeCache, Stop, native::NativeSession},
    state::NativeControl,
};

impl Registration {
    pub(in crate::runtime) fn exclusive(&self) -> io::Result<super::super::atomic_sync::Exclusive> {
        self.atomic.exclusive()
    }

    /// # Safety
    /// 产物、Frame、窗口和可选目录须保持存活；exclusive只由持有排他许可的调用传入。
    #[inline]
    pub(in crate::runtime) unsafe fn execute(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        address: u64,
        exclusive: bool,
        message: Option<&AtomicU32>,
        native: Option<(&NativeCache, &mut NativeSession)>,
    ) -> io::Result<Option<Stop>> {
        let error = self.slot().error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        self.prepare_atomic_process()?;
        let slot = self.slot();
        if !exclusive {
            self.atomic.enter()?;
        }
        let active = Active {
            executable: AtomicPtr::new(std::ptr::from_ref(executable).cast_mut()),
            frame,
            fault: UnsafeCell::new(None),
            failed: UnsafeCell::new(None),
        };
        let (cache, (stamps, session)) = match native {
            Some((cache, session)) => (Some(cache), session.begin()),
            None => (None, (std::ptr::null_mut(), 0)),
        };
        let entry = NativeControl {
            pending: &slot.pending,
            message: message.map_or(std::ptr::null(), std::ptr::from_ref),
            dispatch: cache.map_or(0, |_| asm::dispatch_address()),
            cache: cache.map_or(std::ptr::null(), |cache| std::ptr::from_ref(cache).cast()),
            slots: cache.map_or(std::ptr::null_mut(), |cache| {
                cache.slots_for(frame.isa()).cast()
            }),
            current: std::ptr::from_ref(&active.executable).cast(),
            // 读取先于 shim_enter 的 ISB；并发新发布最多再同步一次。
            seen: UnsafeCell::new(cache.map_or(0, NativeCache::publication_epoch)),
            stamps,
            session,
            scratch: UnsafeCell::new([0; 13]),
            atomic_exclusive: u64::from(exclusive),
        };
        slot.active
            .store((&active as *const Active).cast_mut(), Ordering::Release);
        let target = executable.artifact.target();
        let x64 = frame.isa() == crate::source::Isa::X64;
        let dit = !x64 && target.guest_a64().dit();
        if x64 {
            asm::memory_barrier();
        }
        // SAFETY: 本栈帧保留Active和NativeControl，发布产物已核对目标特性；同步信号可恢复。
        let pstate = unsafe { asm::enter(active.frame, address, dit, &entry) };
        if x64 {
            // 普通退出、故障、通知和内部原子出口都先完成顺序，再释放执行许可。
            asm::memory_barrier();
        }
        if !exclusive {
            self.atomic.release();
        }
        slot.active.store(std::ptr::null_mut(), Ordering::Release);
        // SAFETY: native已返回且active已撤下，同线程handler不再改写本次结果。
        if let Some(error) = unsafe { *active.failed.get() } {
            return Err(io::Error::other(error));
        }
        let error = slot.error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        // SAFETY: 与failed相同，当前线程独占已经停止的调用结果。
        if let Some(fault) = unsafe { *active.fault.get() } {
            return Ok(Some(Stop::Fault(fault)));
        }
        if pstate == asm::INTERRUPTED {
            return Ok(Some(Stop::Interrupted));
        }
        if !x64 {
            frame.merge_a64_pstate(pstate, target.a64_pstate_mask());
        }
        Ok(None)
    }
}
