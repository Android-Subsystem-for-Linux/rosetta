//! 当前调用的 native 门；控制字指针只借用到宿主现场恢复完成。
use super::*;
use crate::{
    runtime::{NativeCache, Stop, native::NativeSession},
    state::NativeControl,
};

impl Registration {
    #[inline]
    pub(in crate::runtime) unsafe fn execute(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        address: u64,
        message: Option<&AtomicU32>,
        native: Option<(&NativeCache, &mut NativeSession)>,
    ) -> io::Result<Option<Stop>> {
        self.atomic.enter();
        let slot = unsafe { self.slot.as_ref() };
        let error = slot.error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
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
            current: std::ptr::from_ref(&active.executable).cast(),
            // 读取先于 shim_enter 的 ISB；并发新发布最多再同步一次。
            seen: UnsafeCell::new(cache.map_or(0, NativeCache::publication_epoch)),
            stamps,
            session,
            scratch: UnsafeCell::new([0; 13]),
            atomic_shared: self.atomic.shared(),
            atomic_reader: self.atomic.reader(),
            atomic_owner: self.atomic.owner(),
        };
        slot.active
            .store((&active as *const Active).cast_mut(), Ordering::Release);
        let target = executable.artifact.target();
        let dit = frame.isa() == crate::source::Isa::A64 && target.guest_a64().dit();
        let pstate = unsafe { asm::enter(active.frame, address, dit, &entry) };
        self.atomic.release();
        slot.active.store(std::ptr::null_mut(), Ordering::Release);
        if let Some(error) = unsafe { *active.failed.get() } {
            return Err(io::Error::other(error));
        }
        let error = slot.error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        if let Some(fault) = unsafe { *active.fault.get() } {
            return Ok(Some(Stop::Fault(fault)));
        }
        if pstate == asm::INTERRUPTED {
            return Ok(Some(Stop::Interrupted));
        }
        if frame.isa() == crate::source::Isa::A64 {
            frame.merge_a64_pstate(pstate, target.a64_pstate_mask());
        }
        Ok(None)
    }
}
