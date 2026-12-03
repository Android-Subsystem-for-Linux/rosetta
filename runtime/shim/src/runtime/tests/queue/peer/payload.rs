use super::*;

impl Peer {
    pub fn seed(&self, id: u32, frame: &Frame) {
        // 没有执行者拥有此CID时，测试producer才写普通payload。
        self.write_frame(id, frame);
        self.tc_word(id, THREAD_CONTEXT_THREAD_ID_OFFSET)
            .store(SYSTRAP_INVALID_THREAD_ID, Ordering::Relaxed);
        self.tc_word(id, THREAD_CONTEXT_INTERRUPT_OFFSET)
            .store(0, Ordering::Relaxed);
        self.tc_word(id, THREAD_CONTEXT_SENTRY_FAST_PATH_OFFSET)
            .store(1, Ordering::Relaxed);
        self.tc_wide(id, THREAD_CONTEXT_ACKED_TIME_OFFSET)
            .store(0, Ordering::Relaxed);
        self.tc_word(id, THREAD_CONTEXT_STATE_OFFSET)
            .store(SYSMSG__CONTEXT_STATE_NONE, Ordering::Release);
    }

    pub fn write_frame(&self, id: u32, frame: &Frame) {
        self.write(id, THREAD_CONTEXT_REGS__REGS_OFFSET, frame.gpr);
        self.write(id, THREAD_CONTEXT_REGS__SP_OFFSET, frame.sp);
        self.write(id, THREAD_CONTEXT_REGS__PC_OFFSET, frame.pc);
        self.write(id, THREAD_CONTEXT_REGS__PSTATE_OFFSET, frame.flags);
        self.write(id, THREAD_CONTEXT_TLS_OFFSET, frame.tls[0]);
        self.write(id, THREAD_CONTEXT_FP_STATE_OFFSET, frame.fpsr as u32);
        self.write(
            id,
            THREAD_CONTEXT_FP_STATE_OFFSET + FPCR_OFFSET,
            frame.fpcr as u32,
        );
        self.write(id, THREAD_CONTEXT_FP_STATE_OFFSET + Q_OFFSET, frame.q);
    }

    pub fn read_frame(&self, id: u32) -> Frame {
        let mut frame = Frame::new(Isa::A64);
        frame.gpr = self.read(id, THREAD_CONTEXT_REGS__REGS_OFFSET);
        frame.sp = self.read(id, THREAD_CONTEXT_REGS__SP_OFFSET);
        frame.pc = self.read(id, THREAD_CONTEXT_REGS__PC_OFFSET);
        frame.flags = self.read(id, THREAD_CONTEXT_REGS__PSTATE_OFFSET);
        frame.tls[0] = self.read(id, THREAD_CONTEXT_TLS_OFFSET);
        frame.fpsr = u64::from(self.read::<u32>(id, THREAD_CONTEXT_FP_STATE_OFFSET));
        frame.fpcr = u64::from(self.read::<u32>(id, THREAD_CONTEXT_FP_STATE_OFFSET + FPCR_OFFSET));
        frame.q = self.read(id, THREAD_CONTEXT_FP_STATE_OFFSET + Q_OFFSET);
        frame
    }
}
