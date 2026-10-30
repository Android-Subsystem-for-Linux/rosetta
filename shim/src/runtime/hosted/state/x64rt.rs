use super::*;
use crate::{
    ir::ExitKind,
    runtime::signal::Fault as ExecutionFault,
    source::Isa,
    state::Frame,
    x64rt::{X64EMU_STATE_SIZE, X64rtEvent, X64rtExit, layout::x64emu_s},
};

impl State {
    pub(super) fn x64rt_transition(&self, frame: &mut Frame, kind: ExitKind) -> io::Result<()> {
        if frame.isa() != Isa::A64 || kind != ExitKind::X64rtEnter {
            return Err(io::Error::other("invalid x64rt gate transition"));
        }
        let pointer = frame.gpr[0];
        let bytes = self.read_x64emu(pointer)?;
        frame.enter_x64emu(&bytes, pointer);
        Ok(())
    }

    pub(super) fn x64rt_syscall(&self, frame: &mut Frame) -> io::Result<()> {
        self.x64rt_return(
            frame,
            X64rtEvent {
                exit: X64rtExit::Syscall,
                detail: 0,
            },
        )
    }

    pub(super) fn x64rt_return(&self, frame: &mut Frame, event: X64rtEvent) -> io::Result<()> {
        if frame.isa() != Isa::X64 || frame.x64rt == 0 {
            return Err(io::Error::other("x64 gate return has no x64emu_t"));
        }
        let pointer = frame.x64rt;
        let mut bytes = self.read_x64emu(pointer)?;
        frame.export_x64emu(&mut bytes);
        self.space
            .lock()
            .expect("hosted address space poisoned")
            .write_private(pointer, &bytes)?;
        frame.resume_x64rt(event);
        Ok(())
    }

    /// 返回 Some 表示 shim 已识别的 x64 软件事件，不能再交给 Sentry 变成宿主信号。
    /// None 是实际内存/原生故障，仍由 Sentry 完成后回到 Box64 的原生信号处理器。
    pub(super) fn x64rt_fault_event(fault: &ExecutionFault) -> Option<X64rtEvent> {
        if fault.native_pc.is_some() || fault.signal() == libc::SIGCHLD {
            return None;
        }
        let exit = match fault.signal() {
            libc::SIGTRAP if fault.code() == libc::SI_KERNEL => X64rtExit::Breakpoint,
            libc::SIGBUS if fault.code() == libc::SI_KERNEL => X64rtExit::StackFault,
            libc::SIGSEGV
                if fault.code() == libc::SI_KERNEL
                    || fault.syndrome == Some(crate::runtime::execution::X64_SOFTWARE_GP_ESR) =>
            {
                X64rtExit::GeneralProtection
            }
            libc::SIGFPE if fault.code() == linux_raw_sys::general::FPE_INTDIV as i32 => {
                X64rtExit::DivideError
            }
            libc::SIGFPE => X64rtExit::FloatingPoint,
            _ => return None,
        };
        Some(X64rtEvent {
            exit,
            detail: if exit == X64rtExit::FloatingPoint {
                fault.code() as u64
            } else {
                0
            },
        })
    }

    fn read_x64emu(&self, pointer: u64) -> io::Result<Vec<u8>> {
        if pointer == 0 {
            return Err(io::Error::other("null x64emu_t gate pointer"));
        }
        let bytes = self
            .space
            .lock()
            .expect("hosted address space poisoned")
            .read_source_bytes(pointer, X64EMU_STATE_SIZE)?;
        if bytes.len() != X64EMU_STATE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "short x64emu_t read at {pointer:#x}: expected={} actual={}",
                    X64EMU_STATE_SIZE,
                    bytes.len()
                ),
            ));
        }
        Ok(bytes)
    }
}

const _: () = assert!(size_of::<x64emu_s>() >= X64EMU_STATE_SIZE);
