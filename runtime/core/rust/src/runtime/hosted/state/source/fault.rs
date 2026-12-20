use super::*;
use crate::{ir::ExitKind, source::Isa, state::Frame};

const INSTRUCTION_ABORT: u64 = (0x20 << 26) | (1 << 25);

impl State {
    pub(super) fn unmapped_instruction(pc: u64, permission: bool) -> Fault {
        let code = if permission {
            linux_raw_sys::general::SEGV_ACCERR
        } else {
            linux_raw_sys::general::SEGV_MAPERR
        };
        let mut fault = Fault::software(libc::SIGSEGV, code as i32, pc);
        // 由逻辑映射确定的虚拟取指异常，非内核实际交付的 ESR。
        fault.syndrome = Some(INSTRUCTION_ABORT | if permission { 0xf } else { 0x7 });
        fault
    }

    pub(super) fn fetch_fault(
        &self,
        execution: &mut ExecutionThread,
        pc: u64,
        base: u64,
    ) -> io::Result<Result<Vec<u8>, Stop>> {
        let fetch = self.code.lock().expect("hosted code poisoned").fetch();
        let mut frame = Frame::new(Isa::A64);
        frame.gpr[0] = pc;
        match unsafe { execution.run(&fetch, &mut frame, base) }? {
            Stop::Boundary(ExitKind::Fallthrough) => {
                Ok(Ok((frame.gpr[0] as u32).to_le_bytes().to_vec()))
            }
            Stop::Interrupted => Ok(Err(Stop::Interrupted)),
            Stop::Fault(mut fault) => {
                if !matches!(fault.signal(), libc::SIGSEGV | libc::SIGBUS)
                    || fault.address() != pc
                    || fault.native_pc.is_none()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "source load failed outside its memory access",
                    ));
                }
                if fault.signal() == libc::SIGSEGV {
                    let syndrome = fault.syndrome.ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "source read fault lacks A64 syndrome",
                        )
                    })?;
                    if syndrome >> 26 & 0x3f != 0x24 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "source read did not fault with a data abort",
                        ));
                    }
                    // 保留实际数据故障的 FSC，转换为虚拟取指异常供 Sentry 分类。
                    fault.syndrome = Some(INSTRUCTION_ABORT | (syndrome & 0x3f));
                }
                Ok(Err(Stop::Fault(fault)))
            }
            Stop::Boundary(_) => Err(io::Error::other("source load returned an invalid boundary")),
        }
    }
}
