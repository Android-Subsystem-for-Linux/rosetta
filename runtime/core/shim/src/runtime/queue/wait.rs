use super::*;

impl<'q> Thread<'q> {
    /// 按原计数规则取得一次 Context；停止只表示本线程可以退出，不代替 join。
    pub fn wait(&mut self, control: &RunControl) -> io::Result<Option<Context<'_, 'q>>> {
        if control.is_stopping() {
            return Ok(None);
        }
        if !self.active {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "inactive queue thread cannot restart",
            ));
        }
        self.queue
            .word(CONTEXT_QUEUE_NUM_SPINNING_THREADS_OFFSET)
            .fetch_add(1, Ordering::AcqRel);
        self.state(SYSMSG__THREAD_STATE_PREP);
        let mut deactivated = None;
        let result = (|| {
            if let Some(id) = self.take_id(control)? {
                return Ok(Some(id));
            }
            if self
                .queue
                .word(CONTEXT_QUEUE_FAST_PATH_DISABLED_OFFSET)
                .load(Ordering::Acquire)
                == 0
            {
                return self.fast(control, &mut deactivated);
            }
            Ok(None)
        })();
        // fast 可为降低活跃线程数而先撤销本线程计数；只记它实际承担的义务。
        let remaining = if result.as_ref().is_ok_and(Option::is_none) {
            deactivated.unwrap_or_else(|| self.deactivate())
        } else {
            self.queue
                .word(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET)
                .load(Ordering::Acquire)
        };
        self.queue
            .word(CONTEXT_QUEUE_NUM_SPINNING_THREADS_OFFSET)
            .fetch_sub(1, Ordering::AcqRel);
        let id = match result? {
            Some(id) => Some(id),
            None => self.sleep(remaining, control)?,
        };
        Ok(id.map(|id| unsafe { Context::from_slot(self, id) }))
    }

    fn fast(
        &mut self,
        control: &RunControl,
        deactivated: &mut Option<u32>,
    ) -> io::Result<Option<u32>> {
        if !self.queue.spinners.push(0) {
            return Ok(None);
        }
        self.queue
            .word(CONTEXT_QUEUE_USED_FAST_PATH_OFFSET)
            .store(1, Ordering::Release);
        loop {
            match self.take_id(control) {
                Ok(Some(id)) => {
                    self.queue.spinners.remove_first(0);
                    return Ok(Some(id));
                }
                Err(error) => {
                    self.queue.spinners.remove_first(0);
                    return Err(error);
                }
                Ok(None) => (),
            }
            if control.is_stopping()
                || self
                    .queue
                    .word(CONTEXT_QUEUE_FAST_PATH_DISABLED_OFFSET)
                    .load(Ordering::Acquire)
                    != 0
            {
                self.queue.spinners.remove_first(0);
                return Ok(None);
            }
            let active = self.queue.word(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET);
            let count = active.load(Ordering::Acquire);
            if self
                .queue
                .word(CONTEXT_QUEUE_NUM_AWAKE_CONTEXTS_OFFSET)
                .load(Ordering::Acquire)
                < count
                && active
                    .compare_exchange(
                        count,
                        count.wrapping_sub(1),
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
            {
                self.active = false;
                *deactivated = Some(count.wrapping_sub(1));
                self.queue.spinners.remove_first(0);
                return Ok(None);
            }
            if self.queue.spinners.remove_first(self.queue.deep_sleep) {
                return Ok(None);
            }
            std::hint::spin_loop();
        }
    }

    fn sleep(&mut self, remaining: u32, control: &RunControl) -> io::Result<Option<u32>> {
        self.state(SYSMSG__THREAD_STATE_ASLEEP);
        // 不能只观察一次空队列：Sentry 可能刚因 active>=contexts 而不 kick。
        if remaining
            < self
                .queue
                .word(CONTEXT_QUEUE_NUM_ACTIVE_CONTEXTS_OFFSET)
                .load(Ordering::Acquire)
            && let Some(id) = self.take_id(control)?
        {
            self.activate();
            return Ok(Some(id));
        }
        loop {
            if control.is_stopping() {
                return Ok(None);
            }
            if control.take_collect(&mut self.collect_epoch) {
                crate::runtime::purge_thread_heap();
            }
            if self.decrement_wakeup() {
                if let Some(id) = self.take_id(control)? {
                    self.activate();
                    return Ok(Some(id));
                }
                continue;
            }
            let result = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.queue
                        .word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
                        .as_ptr(),
                    libc::FUTEX_WAIT,
                    0u32,
                    std::ptr::null::<libc::timespec>(),
                )
            };
            if result < 0 {
                let error = io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
                    return Err(error);
                }
            }
        }
    }
}
