//! SIGCHLD 通知只促使当前调用返回；Linux Context 中断仍由共享 Interrupt 决定。
use super::*;
use crate::runtime::context::SignalContext;
use std::os::fd::OwnedFd;

impl Slot {
    pub(super) fn receivers(&self) -> [Option<&pipe::ThreadReceiver>; 3] {
        // SAFETY: 接收端只归当前线程，替换时屏蔽全部托管信号；handler只读已发布值。
        unsafe {
            [
                (&*self.receiver.get()).as_ref(),
                (&*self.local.get()).as_ref(),
                (&*self.atomic_receiver.get()).as_ref(),
            ]
        }
    }

    pub(super) fn has_atomic_receiver(&self) -> bool {
        // SAFETY: 同receivers，只有本线程在屏蔽区间改变该Option。
        unsafe { (&*self.atomic_receiver.get()).is_some() }
    }

    fn receive(&self) -> bool {
        let mut received = false;
        // 标准 SIGCHLD 会合并多个来源，不能按一个 si_fd 只读其中一边。
        // 每个来源各一次有界 read；没有通知的入场不会调用本方法。
        for receiver in self.receivers().into_iter().flatten() {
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
        let slot = self.slot();
        // SAFETY: 当前线程仅查询已发布接收端，替换发生在后面的屏蔽区间。
        if unsafe { &*slot.receiver.get() }.is_some() {
            return Err(io::Error::from_raw_os_error(libc::EALREADY));
        }
        let mask = mask::Mask::block()?;
        let receiver = pipe::ThreadReceiver::bind(fd)?;
        // SAFETY: 六个托管信号均被Mask屏蔽，且当前线程拥有唯一写入权。
        unsafe { *slot.receiver.get() = Some(receiver) };
        slot.receive(); // arm 不重放旧边沿，发布后补读绑定前的数据/EOF。
        let error = slot.error.load(Ordering::Acquire);
        self.previous_blocked.get_or_insert(mask.was_blocked());
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        // 专用执行线程在附着期明确启用控制信号，Drop 只恢复这一位。
        mask.unblock()
    }

    pub(in crate::runtime) fn create_wake(&mut self) -> io::Result<wake::Wake> {
        let slot = self.slot();
        // SAFETY: 当前线程仅查询已经发布的local接收端。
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
        // SAFETY: 当前线程已屏蔽全部会读取接收端的托管信号。
        unsafe { *slot.local.get() = Some(receiver) };
        slot.receive();
        let error = slot.error.load(Ordering::Acquire);
        self.previous_blocked.get_or_insert(true);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        mask.unblock()?;
        Ok(writer)
    }

    fn install_atomic_wake(&mut self) -> io::Result<()> {
        let slot = self.slot();
        let (writer, reader) = wake::Wake::pair()?;
        let receiver = pipe::ThreadReceiver::bind_local(reader)?;
        // SAFETY: 调用者在登记/替换接收端期间屏蔽所有托管信号，Slot仍由本线程持有。
        unsafe {
            *slot.atomic_receiver.get() = Some(receiver);
        }
        self.atomic.set_wake(writer);
        Ok(())
    }

    pub(super) fn prepare_atomic_process(&mut self) -> io::Result<()> {
        let forked = self.atomic.reset_after_fork();
        let slot = self.slot();
        // SAFETY: 公共控制源只在本线程的屏蔽区间发布，此处没有并发写入者。
        let bound = unsafe { (&*slot.receiver.get()).is_some() || (&*slot.local.get()).is_some() };
        if bound && (forked || !slot.has_atomic_receiver()) {
            let _mask = mask::Mask::block()?;
            // SAFETY: 托管信号已屏蔽；fork继承的OFD仍归父线程，必须创建新接收端，
            // 不能通过修改继承OFD的owner重定向父进程通知。
            unsafe {
                *slot.atomic_receiver.get() = None;
            }
            self.install_atomic_wake()?;
        }
        Ok(())
    }

    /// 必须在读取当前 Context.Interrupt 之前确认旧通知；run 本身不清
    /// pending，否则会丢掉最后一次共享检查与 native entry 之间的通知。
    pub(in crate::runtime) fn acknowledge_interrupt(&mut self) -> io::Result<bool> {
        let slot = self.slot();
        let pending = slot.pending.load(Ordering::Acquire) != 0
            && slot.pending.swap(0, Ordering::AcqRel) != 0;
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
        // SAFETY: 成功创建的key在进程生命周期内保持有效，不会被删除或复用。
        unsafe { libc::pthread_getspecific(*key).cast() }
    }

    /// 已绑定的执行线程把 SIGCHLD 留给既定控制用途；未绑定宿主线程
    /// 仍走原生 handler 链。这里只读一批，不依赖 si_code 的异步 union。
    pub(super) unsafe fn control(raw: *mut libc::c_void) -> bool {
        // SAFETY: TLS在节点释放前清除；清除失败时保留inactive节点。
        let Some(slot) = (unsafe { Self::current().as_ref() }) else {
            return false;
        };
        if slot
            .receivers()
            .into_iter()
            .all(|receiver| receiver.is_none())
        {
            return false;
        }
        if !slot.receive() && slot.pending.load(Ordering::Acquire) == 0 {
            return true;
        }
        // SAFETY: 当前线程被信号暂停，已发布Active的栈帧在本handler返回前存活。
        let Some(active) = (unsafe { slot.active.load(Ordering::Acquire).as_ref() }) else {
            return true;
        };
        // SAFETY: raw来自本次SA_SIGINFO回调，handler独占内核提供的ucontext。
        let raw = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
        let pc = raw.uc_mcontext.pc;
        if let Some(abort) = asm::bridge_abort(pc) {
            // 现场已在寄存器中，按普通出口离场；pending 由下次入场确认。
            raw.uc_mcontext.pc = abort;
            return true;
        }
        // SAFETY: 活产物由暂停的调用保留；这里只有同线程只读查询。
        let owner = unsafe { active.owner(pc) };
        if owner.is_none() && !asm::entry_abortable(pc) {
            // Rust/leave 继续正常执行；产物入口前缀检查 sticky pending，
            // leave 完成已形成的事件，不用 SIGCHLD 覆盖 syscall。
            return true;
        }
        slot.active.store(std::ptr::null_mut(), Ordering::Release);
        // SAFETY: active 已撤下，当前 handler 独占本次调用的栈槽与内核 ucontext。
        unsafe { Self::interrupt_active(active, raw, owner) };
        true
    }

    #[cold]
    #[inline(never)]
    unsafe fn interrupt_active(
        active: &Active,
        raw: &mut libc::ucontext_t,
        owner: Option<(&Executable, u32)>,
    ) {
        let mut context = SignalContext::new(raw);
        if let Some((executable, offset)) = owner {
            // SAFETY: active 已经撤下，当前 handler 独占本次调用的栈槽；
            // 只捕获定长寄存器现场，不在信号栈内分配或解码恢复表。
            match context.capture() {
                Ok(native) => unsafe {
                    *active.pending.get() = Some(PendingRecovery {
                        executable,
                        offset,
                        native,
                        kind: RecoveryKind::Interrupt,
                    });
                },
                Err(error) => unsafe {
                    *active.failed.get() = Some(SignalFailure::Context(error));
                },
            }
        }
        // SAFETY: host保存区仍归被暂停的调用，按同一Frame重定向至固定离场入口。
        unsafe { active.redirect(&mut context, true) };
    }
}
