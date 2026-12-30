use super::*;
use crate::{
    ir::ExitKind,
    runtime::{memory::AliasResolution, signal::NativeOutcome},
    source::Isa,
    state::Frame,
};

const INSTRUCTION_ABORT: u64 = (0x20 << 26) | (1 << 25);

pub(super) enum FetchFaultOutcome {
    Bytes(Vec<u8>),
    Stop(Stop),
    NeedsEviction,
}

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
    ) -> io::Result<FetchFaultOutcome> {
        let fetch = self.code.lock().expect("hosted code poisoned").fetch();
        loop {
            let mut frame = Frame::new(Isa::A64);
            frame.gpr[0] = pc;
            frame.window_size = self.window_size;
            frame.page_table = self.page_table_base;
            // SAFETY: `fetch` 为常驻不可变探针，调用方持有执行许可，`base` 与别名池随地址空间存活。
            let outcome = unsafe {
                execution.execute_hosted(
                    &fetch,
                    &mut frame,
                    base,
                    None,
                    self.alias_pool_range.clone(),
                    true,
                )
            }?;
            match outcome {
                NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough)) => {
                    return Ok(FetchFaultOutcome::Bytes(
                        (frame.gpr[0] as u32).to_le_bytes().to_vec(),
                    ));
                }
                NativeOutcome::Stop(Stop::Interrupted) => {
                    return Ok(FetchFaultOutcome::Stop(Stop::Interrupted));
                }
                NativeOutcome::AliasRetry => continue,
                NativeOutcome::AliasBusRetry => {
                    return Ok(FetchFaultOutcome::Stop(Stop::Fault(Fault::software(
                        libc::SIGBUS,
                        libc::BUS_ADRERR,
                        pc,
                    ))));
                }
                NativeOutcome::SoftMmuTrap { kind, guest_ea } => match kind {
                    crate::runtime::signal::SoftMmuTrapKind::OobRead
                    | crate::runtime::signal::SoftMmuTrapKind::OobWrite => {
                        return Ok(FetchFaultOutcome::Stop(Stop::Fault(
                            Self::unmapped_instruction(guest_ea, false),
                        )));
                    }
                    _ => {
                        let mut space = self.space.lock().expect("hosted address space poisoned");
                        match space
                            .ensure_alias_resident(guest_ea, false, false, false)
                            .map_err(io::Error::other)?
                        {
                            AliasResolution::Unmapped => {
                                return Ok(FetchFaultOutcome::Stop(Stop::Fault(
                                    Self::unmapped_instruction(guest_ea, false),
                                )));
                            }
                            AliasResolution::PermissionDenied => {
                                return Ok(FetchFaultOutcome::Stop(Stop::Fault(
                                    Self::unmapped_instruction(guest_ea, true),
                                )));
                            }
                            AliasResolution::NeedsEviction => {
                                return Ok(FetchFaultOutcome::NeedsEviction);
                            }
                            AliasResolution::WatchedWrite(_) | AliasResolution::Resident(_) => {
                                if space.backing_eof_bus(guest_ea) {
                                    return Ok(FetchFaultOutcome::Stop(Stop::Fault(
                                        Fault::software(libc::SIGBUS, libc::BUS_ADRERR, guest_ea),
                                    )));
                                }
                                continue;
                            }
                        }
                    }
                },
                NativeOutcome::Stop(Stop::Fault(mut fault))
                | NativeOutcome::NativeFault { mut fault, .. } => {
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
                    return Ok(FetchFaultOutcome::Stop(Stop::Fault(fault)));
                }
                NativeOutcome::Stop(Stop::Boundary(_) | Stop::TsoUnaligned)
                | NativeOutcome::TsoUnaligned { .. } => {
                    return Err(io::Error::other("source load returned an invalid boundary"));
                }
            }
        }
    }
}
