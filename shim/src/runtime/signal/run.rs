//! 当前调用的 native 门；控制字指针只借用到宿主现场恢复完成。
use super::*;
use crate::runtime::Stop;

#[repr(C)]
pub(in crate::runtime) struct Entry {
    pending: *const AtomicU32,
    message: *const AtomicU32,
}

impl Entry {
    pub(in crate::runtime) const PENDING: usize = std::mem::offset_of!(Self, pending);
    pub(in crate::runtime) const MESSAGE: usize = std::mem::offset_of!(Self, message);
}

impl Registration {
    #[inline]
    pub(in crate::runtime) unsafe fn execute(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        address: u64,
        message: Option<&AtomicU32>,
    ) -> io::Result<Option<Stop>> {
        let slot = unsafe { self.slot.as_ref() };
        let error = slot.error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        let entry = Entry {
            pending: &slot.pending,
            message: message.map_or(std::ptr::null(), |message| message as *const _),
        };
        let active = Active {
            executable,
            frame,
            fault: UnsafeCell::new(None),
            failed: UnsafeCell::new(None),
        };
        slot.active
            .store((&active as *const Active).cast_mut(), Ordering::Release);
        let target = executable.artifact.target();
        let dit = frame.isa() == crate::source::Isa::A64 && target.guest_a64().dit();
        let pstate = unsafe { asm::enter(active.frame, address, dit, &entry) };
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
