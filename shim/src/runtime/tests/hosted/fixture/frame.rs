use super::*;

#[cfg(target_os = "android")]
const FPCR: usize = std::mem::offset_of!(ndk_sys::fpsimd_context, fpcr)
    - std::mem::offset_of!(ndk_sys::fpsimd_context, fpsr);
#[cfg(target_os = "android")]
const Q: usize = std::mem::offset_of!(ndk_sys::fpsimd_context, vregs)
    - std::mem::offset_of!(ndk_sys::fpsimd_context, fpsr);
#[cfg(target_os = "linux")]
const FPCR: usize = std::mem::offset_of!(libc::user_fpsimd_struct, fpcr)
    - std::mem::offset_of!(libc::user_fpsimd_struct, fpsr);
#[cfg(target_os = "linux")]
const Q: usize = FPCR + size_of::<u32>();

impl Fixture {
    pub fn frame(pc: u64) -> Frame {
        let mut frame = Frame::new(Isa::A64);
        frame.gpr = std::array::from_fn(|n| 0x1234_5678_0000_0000 + n as u64 * 0x101_0307);
        frame.gpr[8] = libc::SYS_getpid as u64;
        frame.sp = 0x18000;
        frame.pc = pc;
        frame.flags = 0xa000_0000;
        frame.tls[0] = 0x1122_3344_5566_7788;
        frame.q = std::array::from_fn(|n| std::array::from_fn(|i| (n * 11 + i) as u8 ^ 0xa7));
        frame.fpsr = 0x0800_0001;
        frame.fpcr = 0x0040_0000;
        frame
    }

    pub fn write_frame_cid(&self, cid: u32, frame: &Frame) {
        self.tc_write_cid(cid, THREAD_CONTEXT_REGS__REGS_OFFSET, frame.gpr);
        self.tc_write_cid(cid, THREAD_CONTEXT_REGS__SP_OFFSET, frame.sp);
        self.tc_write_cid(cid, THREAD_CONTEXT_REGS__PC_OFFSET, frame.pc);
        self.tc_write_cid(cid, THREAD_CONTEXT_REGS__PSTATE_OFFSET, frame.flags);
        self.tc_write_cid(cid, THREAD_CONTEXT_TLS_OFFSET, frame.tls[0]);
        self.tc_write_cid(cid, THREAD_CONTEXT_FP_STATE_OFFSET, frame.fpsr as u32);
        self.tc_write_cid(
            cid,
            THREAD_CONTEXT_FP_STATE_OFFSET + FPCR,
            frame.fpcr as u32,
        );
        self.tc_write_cid(cid, THREAD_CONTEXT_FP_STATE_OFFSET + Q, frame.q);
    }

    pub fn read_frame(&self) -> Frame {
        self.read_frame_cid(CID)
    }

    pub fn read_frame_cid(&self, cid: u32) -> Frame {
        let mut frame = Frame::new(Isa::A64);
        frame.gpr = self.tc_read_cid(cid, THREAD_CONTEXT_REGS__REGS_OFFSET);
        frame.sp = self.tc_read_cid(cid, THREAD_CONTEXT_REGS__SP_OFFSET);
        frame.pc = self.tc_read_cid(cid, THREAD_CONTEXT_REGS__PC_OFFSET);
        frame.flags = self.tc_read_cid(cid, THREAD_CONTEXT_REGS__PSTATE_OFFSET);
        frame.tls[0] = self.tc_read_cid(cid, THREAD_CONTEXT_TLS_OFFSET);
        frame.fpsr = u64::from(self.tc_read_cid::<u32>(cid, THREAD_CONTEXT_FP_STATE_OFFSET));
        frame.fpcr = u64::from(self.tc_read_cid::<u32>(cid, THREAD_CONTEXT_FP_STATE_OFFSET + FPCR));
        frame.q = self.tc_read_cid(cid, THREAD_CONTEXT_FP_STATE_OFFSET + Q);
        frame
    }

    pub fn tc_read<T: Copy>(&self, offset: usize) -> T {
        self.tc_read_cid(CID, offset)
    }

    fn tc_read_cid<T: Copy>(&self, cid: u32, offset: usize) -> T {
        self.memory.read(
            CTX_FILE
                + u64::from(cid) * SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64
                + offset as u64,
        )
    }

    fn tc_write_cid<T: Copy>(&self, cid: u32, offset: usize, value: T) {
        self.memory.write(
            CTX_FILE
                + u64::from(cid) * SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64
                + offset as u64,
            value,
        );
    }
}
