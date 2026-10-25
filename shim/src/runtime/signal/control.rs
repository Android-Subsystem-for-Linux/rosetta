//! SIGCHLD 通知只促使当前调用返回；Linux Context 中断仍由共享 Interrupt 决定。
use super::*;
use crate::runtime::context::SignalContext;
use std::os::fd::OwnedFd;

impl Slot {
    fn receive(&self) -> bool {
        let mut received = false;
        // 标准 SIGCHLD 会合并多个来源，不能按一个 si_fd 只读其中一边。
        // 每个来源各一次有界 read；没有通知的入场不会调用本方法。
        for receiver in [self.receiver.get(), self.local.get()] {
            let Some(receiver) = (unsafe { &*receiver }) else {
                continue;
            };
            let error = match receiver.drain() {
                pipe::Drain::Empty => continue,
                pipe::Drain::Read(_) | pipe::Drain::Interrupted => 0,
                pipe::Drain::Closed => libc::EPIPE,
                pipe::Drain::Error(error) => error.raw_os_error(),
            };
            if error != 0 {
                let _ = self
                    .error
                    .compare_exchange(0, error, Ordering::Release, Ordering::Relaxed);
            }
            // Read 不证明排空。保留后续一批的义务，直到实际 AGAIN；
            // 读完不能清 pending，避免覆盖嵌套通知。
            self.pending.store(1, Ordering::Release);
            received = true;
        }
        received
    }
}

impl Registration {
    pub(in crate::runtime) fn bind_interrupt(&mut self, fd: OwnedFd) -> io::Result<()> {
        let slot = unsafe { self.slot.as_ref() };
        if unsafe { &*slot.receiver.get() }.is_some() {
            return Err(io::Error::from_raw_os_error(libc::EALREADY));
        }
        let mask = mask::Mask::block()?;
        let receiver = pipe::ThreadReceiver::bind(fd)?;
        // 六个可能读取 receiver 的托管信号均已屏蔽；此后 receiver 在
        // TLS 活期内不移动/替换，其余五位在冷绑定结束时恢复原状态。
        unsafe { *slot.receiver.get() = Some(receiver) };
        self.previous_blocked.get_or_insert(mask.was_blocked());
        slot.receive(); // arm 不重放旧边沿，发布后补读绑定前的数据/EOF。
        let error = slot.error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        // 专用执行线程在附着期明确启用控制信号，Drop 只恢复这一位。
        mask.unblock()
    }

    pub(in crate::runtime) fn create_wake(&mut self) -> io::Result<wake::Wake> {
        let slot = unsafe { self.slot.as_ref() };
        if unsafe { &*slot.local.get() }.is_some() {
            return Err(io::Error::from_raw_os_error(libc::EALREADY));
        }
        let mask = mask::Mask::block()?;
        // 目标是专用原生线程。原 mask 必须在出生时就屏蔽 CHLD，保证
        // 注销恢复后仍屏蔽，晚通知不能在 TLS 退出尾窗调用宿主旧 handler。
        if !mask.was_blocked() || self.previous_blocked == Some(false) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let (writer, reader) = wake::Wake::pair()?;
        let receiver = pipe::ThreadReceiver::bind_local(reader)?;
        unsafe { *slot.local.get() = Some(receiver) };
        self.previous_blocked.get_or_insert(true);
        slot.receive();
        let error = slot.error.load(Ordering::Acquire);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        mask.unblock()?;
        Ok(writer)
    }

    /// 必须在读取当前 Context.Interrupt 之前确认旧通知；run 本身不清
    /// pending，否则会丢掉最后一次共享检查与 native entry 之间的通知。
    pub(in crate::runtime) fn acknowledge_interrupt(&mut self) -> io::Result<bool> {
        let slot = unsafe { self.slot.as_ref() };
        let pending = slot.pending.swap(0, Ordering::AcqRel) != 0;
        // 静默路径不进内核。真实 Read 会重新置 pending，下一次再消费一批，
        // 只有读到 AGAIN 才保持清零；读后不能再清，避免覆盖嵌套新通知。
        let received = pending && slot.receive();
        let error = slot.error.load(Ordering::Acquire);
        if error != 0 {
            Err(io::Error::from_raw_os_error(error))
        } else {
            Ok(pending || received)
        }
    }

    pub(super) fn current() -> *mut Slot {
        let Some(key) = OWNER.get().and_then(|result| result.as_ref().ok()) else {
            return std::ptr::null_mut();
        };
        unsafe { libc::pthread_getspecific(*key).cast() }
    }

    /// 已绑定的执行线程把 SIGCHLD 留给既定控制用途；未绑定宿主线程
    /// 仍走原生 handler 链。这里只读一批，不依赖 si_code 的异步 union。
    pub(super) unsafe fn control(raw: *mut libc::c_void) -> bool {
        let Some(slot) = (unsafe { Self::current().as_ref() }) else {
            return false;
        };
        if unsafe { &*slot.receiver.get() }.is_none() && unsafe { &*slot.local.get() }.is_none() {
            return false;
        }
        if !slot.receive() && slot.pending.load(Ordering::Acquire) == 0 {
            return true;
        }
        let Some(active) = (unsafe { slot.active.load(Ordering::Acquire).as_ref() }) else {
            return true;
        };
        let raw = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
        let pc = raw.uc_mcontext.pc;
        let offset = unsafe { active.offset(pc) };
        if offset.is_none() && !asm::entry_abortable(pc) {
            // Rust/prefix/leave 都继续正常执行；prefix 检查 sticky pending，
            // leave 完成已形成的事件，不用 SIGCHLD 覆盖 syscall。
            return true;
        }
        slot.active.store(std::ptr::null_mut(), Ordering::Release);
        let mut context = SignalContext::new(raw);
        if let Some(offset) = offset
            // SAFETY: 当前执行者与信号现场在同线程恢复期间保持存活。
            && let Err(error) = unsafe { active.recover(&mut context, offset, false) }
        {
            unsafe { *active.failed.get() = Some(error) };
        }
        unsafe { active.redirect(&mut context, true) };
        true
    }
}
