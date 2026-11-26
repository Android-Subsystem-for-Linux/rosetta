use super::*;

impl<'q> Thread<'q> {
    /// 在 Start 闸已由 Sentry 初始化 Msg 后、实际执行线程内绑定。
    /// 校验成功后固定 Msg 覆盖页至 AS 退役，不把 AS 借用带到运行期。
    ///
    /// # Safety
    /// 与 Queue::new 的稳定映射要求相同；逻辑线程 ID 全活期唯一，
    /// 仅在旧 Thread 真正退出并 join 后才能复用。不跨线程移动该对象。
    pub unsafe fn new(
        queue: &'q Queue,
        space: &mut AddressSpace,
        address: u64,
        id: u32,
        memory: &FileResource,
    ) -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        if id == SYSTRAP_INVALID_THREAD_ID || !address.is_multiple_of(MSG_ALIGN as u64) {
            return Err(invalid());
        }
        let end = address.checked_add(MSG_SIZE as u64).ok_or_else(invalid)?;
        let message = shared::mapping(
            space,
            address..end,
            memory,
            None,
            libc::PROT_READ | libc::PROT_WRITE,
        )?;
        let word = |offset| -> &AtomicU32 { unsafe { &*message.as_ptr().add(offset).cast() } };
        if word(MSG_STATE_OFFSET).load(Ordering::Acquire) != SYSMSG__THREAD_STATE_INITIALIZING
            || unsafe {
                message
                    .as_ptr()
                    .add(MSG_SELF_OFFSET)
                    .cast::<u64>()
                    .read_volatile()
            } != address
            || word(MSG_THREAD_ID_OFFSET).load(Ordering::Acquire) != id
        {
            return Err(invalid());
        }
        let (_, message_source) = shared::source_range(space, address..end)?;
        for (start, length) in [
            (queue.logical_queue, CONTEXT_QUEUE_SIZE as u64),
            (queue.logical_contexts, STRIDE as u64 * u64::from(CONTEXTS)),
        ] {
            let (identity, source) = shared::source_range(space, start..start + length)?;
            if identity == memory.identity()
                && message_source.start < source.end
                && source.start < message_source.end
            {
                return Err(invalid());
            }
        }
        // 必须在构造 Self 前完成：即使 active=false，Drop 仍会写 Asleep。
        space.pin_protocol(&[shared::pages(address..end)?])?;
        // 从这里开始恰承担一次 active 计数；所有错误必须在此前返回。
        let mut thread = Self {
            queue,
            message,
            id,
            active: false,
            collect_epoch: 0,
            frame: Frame::new(Isa::A64),
            _native_thread: PhantomData,
        };
        queue
            .word(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET)
            .fetch_add(1, Ordering::AcqRel);
        thread.active = true;
        thread.decrement_wakeup();
        Ok(thread)
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub(super) fn msg_word(&self, offset: usize) -> &AtomicU32 {
        unsafe { &*self.message.as_ptr().add(offset).cast() }
    }

    pub(super) fn state(&self, value: u32) {
        self.msg_word(MSG_STATE_OFFSET)
            .store(value, Ordering::Release);
    }

    pub(super) fn decrement_wakeup(&self) -> bool {
        let wakeups = self.queue.word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET);
        let mut value = wakeups.load(Ordering::Acquire);
        while value != 0 {
            match wakeups.compare_exchange_weak(
                value,
                value.wrapping_sub(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => value = actual,
            }
        }
        false
    }

    pub(super) fn deactivate(&mut self) -> u32 {
        if self.active {
            let count = self
                .queue
                .word(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET)
                .fetch_sub(1, Ordering::AcqRel)
                .wrapping_sub(1);
            self.active = false;
            count
        } else {
            self.queue
                .word(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET)
                .load(Ordering::Acquire)
        }
    }

    pub(super) fn activate(&mut self) {
        self.state(SYSMSG__THREAD_STATE_PREP);
        self.queue
            .word(CONTEXT_QUEUE_NUM_ACTIVE_THREADS_OFFSET)
            .fetch_add(1, Ordering::AcqRel);
        self.active = true;
    }
}

impl Drop for Thread<'_> {
    fn drop(&mut self) {
        self.deactivate();
        self.state(SYSMSG__THREAD_STATE_ASLEEP);
    }
}
