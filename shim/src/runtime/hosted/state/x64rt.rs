use super::*;
use crate::{
    ir::ExitKind,
    runtime::signal::Fault as ExecutionFault,
    source::Isa,
    state::Frame,
    x64rt::{
        X64Fault, X64RT_ACTIVE_A64, X64RT_ACTIVE_X64, X64RT_MAGIC, X64RT_VERSION, X64rtControl,
    },
};
use zerocopy::{FromBytes, IntoBytes};

impl State {
    pub(super) fn x64rt_transition(&self, frame: &mut Frame, kind: ExitKind) -> io::Result<()> {
        if frame.isa() != Isa::A64 {
            return Err(io::Error::other("x64rt gate requires an A64 frame"));
        }
        let pointer = frame.gpr[0];
        let saved = frame.export_a64rt();
        let next = self.update_x64rt(pointer, |control, base| {
            Self::require_x64rt_active(control, X64RT_ACTIVE_A64)?;
            // HLT 后的 A64 调用帧不再返回；只保留首次 dispatcher 栈顶，避免死帧叠加。
            let dispatcher_sp = if control.a64.sp == 0 {
                saved.sp
            } else {
                control.a64.sp
            };
            control.a64 = saved;
            control.a64.sp = dispatcher_sp;
            control.active = X64RT_ACTIVE_X64;
            match kind {
                ExitKind::X64rtEnter | ExitKind::X64rtResume => {
                    Ok(Frame::from_x64rt(&control.x64, base, pointer))
                }
                _ => Err(io::Error::other("invalid x64rt transition")),
            }
        })?;
        *frame = next;
        Ok(())
    }

    pub(super) fn x64rt_syscall(&self, frame: &mut Frame) -> io::Result<()> {
        if frame.isa() != Isa::X64 || frame.x64rt == 0 {
            return Err(io::Error::other("x64 syscall has no x64rt control block"));
        }
        let pointer = frame.x64rt;
        let saved = frame.export_x64rt();
        let next = self.update_x64rt(pointer, |control, base| {
            Self::require_x64rt_active(control, X64RT_ACTIVE_X64)?;
            control.x64 = saved;
            control.syscall_active = 1;
            control.active = X64RT_ACTIVE_A64;
            let mut a64 = Frame::from_a64rt(&control.a64, base, pointer);
            a64.pc = control.syscall_gate;
            a64.gpr[0] = pointer;
            Ok(a64)
        })?;
        *frame = next;
        Ok(())
    }

    pub(super) fn x64rt_fault(&self, frame: &mut Frame, fault: ExecutionFault) -> io::Result<()> {
        if frame.isa() != Isa::X64 || frame.x64rt == 0 {
            return Err(io::Error::other("x64 fault has no x64rt control block"));
        }
        let pointer = frame.x64rt;
        let saved = frame.export_x64rt();
        let metadata = self.x64_fault_metadata(frame, &fault)?;
        let next = self.update_x64rt(pointer, |control, base| {
            Self::require_x64rt_active(control, X64RT_ACTIVE_X64)?;
            control.x64 = saved;
            control.fault = metadata;
            control.active = X64RT_ACTIVE_A64;
            let mut a64 = Frame::from_a64rt(&control.a64, base, pointer);
            a64.pc = control.fault_gate;
            a64.gpr[0] = pointer;
            Ok(a64)
        })?;
        *frame = next;
        Ok(())
    }

    fn x64_fault_metadata(&self, frame: &Frame, fault: &ExecutionFault) -> io::Result<X64Fault> {
        let mut metadata = X64Fault {
            info: *fault.info().bytes(),
            pending: 1,
            ..X64Fault::default()
        };
        match fault.signal() {
            libc::SIGTRAP => metadata.trap_number = 3,
            libc::SIGBUS => metadata.trap_number = 12,
            libc::SIGSEGV if fault.code() == libc::SI_KERNEL => {
                let bytes = self
                    .space
                    .lock()
                    .expect("hosted address space poisoned")
                    .read_source_bytes(frame.pc, 2)?;
                if bytes.len() == 2 && bytes[0] == 0xcd {
                    let vector = u64::from(bytes[1]);
                    metadata.trap_number = 13;
                    metadata.error_code = (vector << 3) | 2;
                } else {
                    metadata.trap_number = 13;
                }
            }
            libc::SIGSEGV => {
                metadata.trap_number = 14;
                let instruction_abort = fault
                    .syndrome
                    .is_some_and(|esr| matches!((esr >> 26) & 0x3f, 0x20 | 0x21));
                metadata.error_code = if instruction_abort { 20 } else { 4 };
            }
            _ => {}
        }
        Ok(metadata)
    }

    fn update_x64rt(
        &self,
        pointer: u64,
        update: impl FnOnce(&mut X64rtControl, u64) -> io::Result<Frame>,
    ) -> io::Result<Frame> {
        let space = self.space.lock().expect("hosted address space poisoned");
        let base = space.window_base()?;
        let bytes = space.read_source_bytes(pointer, size_of::<X64rtControl>())?;
        if bytes.len() != size_of::<X64rtControl>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("short x64rt control read at {pointer:#x}: {}", bytes.len()),
            ));
        }
        let mut control = X64rtControl::read_from_bytes(bytes.as_slice()).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid x64rt control at {pointer:#x}: {error}"),
            )
        })?;
        if control.magic != X64RT_MAGIC
            || control.version != X64RT_VERSION
            || control.control_size != size_of::<X64rtControl>() as u64
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "x64rt control identity at {pointer:#x}: magic={:#x} version={} size={}",
                    control.magic, control.version, control.control_size
                ),
            ));
        }
        let next = update(&mut control, base)?;
        space.write_private(pointer, control.as_bytes())?;
        Ok(next)
    }

    fn require_x64rt_active(control: &X64rtControl, expected: u64) -> io::Result<()> {
        if control.active != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "x64rt active state: expected={expected} actual={}",
                    control.active
                ),
            ));
        }
        Ok(())
    }
}
