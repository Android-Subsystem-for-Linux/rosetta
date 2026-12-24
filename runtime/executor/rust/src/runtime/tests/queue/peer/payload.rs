use super::*;

impl Peer {
    pub fn seed(&self, id: u32, frame: &Frame) {
        self.seed_with_flags(id, frame, FLAG_FP_DIRTY);
    }

    pub fn seed_with_flags(&self, id: u32, frame: &Frame, flags: u32) {
        // 没有执行者拥有此 CID 时，测试 producer 才写普通 payload。
        self.write_frame(id, frame);
        self.tc_word(id, CONTEXT_SLOT_OWNER_TID_OFFSET)
            .store(INVALID_THREAD_ID, Ordering::Relaxed);
        self.tc_word(id, CONTEXT_SLOT_LAST_OWNER_TID_OFFSET)
            .store(INVALID_THREAD_ID, Ordering::Relaxed);
        self.tc_word(id, CONTEXT_SLOT_FLAGS_OFFSET)
            .store(flags, Ordering::Relaxed);
        self.tc_word(id, CONTEXT_SLOT_INTERRUPT_OFFSET)
            .store(0, Ordering::Relaxed);
        self.tc_wide(id, CONTEXT_SLOT_DONE_TICKS_OFFSET)
            .store(0, Ordering::Relaxed);
        self.tc_word(id, CONTEXT_SLOT_DOORBELL_OFFSET)
            .store(DOORBELL_RUN_QUEUED, Ordering::Release);
    }

    pub fn write_frame(&self, id: u32, frame: &Frame) {
        self.write(id, CONTEXT_SLOT_REGS_REGS_OFFSET, frame.gpr);
        self.write(id, CONTEXT_SLOT_REGS_SP_OFFSET, frame.sp);
        self.write(id, CONTEXT_SLOT_REGS_PC_OFFSET, frame.pc);
        self.write(id, CONTEXT_SLOT_REGS_PSTATE_OFFSET, frame.flags);
        self.write(id, CONTEXT_SLOT_TLS_OFFSET, frame.tls[0]);
        self.write(id, CONTEXT_SLOT_FP_STATE_OFFSET, frame.fpsr as u32);
        self.write(
            id,
            CONTEXT_SLOT_FP_STATE_OFFSET + FPCR_OFFSET,
            frame.fpcr as u32,
        );
        self.write(id, CONTEXT_SLOT_FP_STATE_OFFSET + Q_OFFSET, frame.q);
    }

    pub fn read_frame(&self, id: u32) -> Frame {
        let mut frame = Frame::new(Isa::A64);
        frame.gpr = self.read(id, CONTEXT_SLOT_REGS_REGS_OFFSET);
        frame.sp = self.read(id, CONTEXT_SLOT_REGS_SP_OFFSET);
        frame.pc = self.read(id, CONTEXT_SLOT_REGS_PC_OFFSET);
        frame.flags = self.read(id, CONTEXT_SLOT_REGS_PSTATE_OFFSET);
        frame.tls[0] = self.read(id, CONTEXT_SLOT_TLS_OFFSET);
        frame.fpsr = u64::from(self.read::<u32>(id, CONTEXT_SLOT_FP_STATE_OFFSET));
        frame.fpcr = u64::from(self.read::<u32>(id, CONTEXT_SLOT_FP_STATE_OFFSET + FPCR_OFFSET));
        frame.q = self.read(id, CONTEXT_SLOT_FP_STATE_OFFSET + Q_OFFSET);
        frame
    }
}
