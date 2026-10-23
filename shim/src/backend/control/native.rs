//! 普通 A64 的跨产物出口与目标 prefix；只保存相对标签，不持运行时指针。
use crate::{
    backend::{CompileError, Compiler},
    ir::ExitKind,
    recovery::Pc,
    state::{Frame, NativeControl},
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation};

#[cfg(test)]
mod tests;

pub(in crate::backend) struct NativeLabels {
    pub(in crate::backend) entry: DynamicLabel,
    exit: DynamicLabel,
    prefix: DynamicLabel,
}

impl NativeLabels {
    pub(in crate::backend) fn new(code: &mut VecAssembler<Aarch64Relocation>) -> Self {
        Self {
            entry: code.new_dynamic_label(),
            exit: code.new_dynamic_label(),
            prefix: code.new_dynamic_label(),
        }
    }
}

impl Compiler {
    pub(super) fn native_exit(&mut self, kind: ExitKind) {
        let target = match &self.native {
            Some(native)
                if matches!(
                    kind,
                    ExitKind::Jump | ExitKind::Call | ExitKind::Return | ExitKind::Fallthrough
                ) =>
            {
                native.exit
            }
            _ => self.stop,
        };
        dynasm!(self.code; .arch aarch64; b =>target);
    }

    pub(in crate::backend) fn chain_offset(&self) -> Result<Option<u32>, CompileError> {
        self.native
            .as_ref()
            .map(|native| {
                self.code
                    .labels()
                    .resolve_dynamic(native.prefix)
                    .map(|offset| offset.0 as u32)
                    .map_err(|error| CompileError::Relocation(error.to_string()))
            })
            .transpose()
    }

    pub(in crate::backend) fn finish_native(&mut self, entry_pc: u64) {
        let stop = self.stop;
        let host_slot = NativeControl::HOST_SLOT;
        let host_entry = Frame::ENTRY;
        self.checkpoint_raw(Pc::Exit, 0, false);
        if let Some(native) = &self.native {
            let exit = native.exit;
            let dispatch = NativeControl::DISPATCH as u32;
            self.code.dynamic_label(exit);
            // Generated code never moves the hardware SP: it is the host save
            // frame. Raw entry probes may supply no Control; a zero dispatcher
            // is the explicit no-catalog path and Frame.ENTRY stays shim_leave.
            // The dispatcher receives this call's Control in x16.
            dynasm!(self.code; .arch aarch64;
                ldr x16, [sp, host_slot]; cbz x16, =>stop;
                ldr x17, [x16, dispatch]; cbz x17, =>stop; br x17);
        }
        self.code.dynamic_label(stop);
        dynasm!(self.code; .arch aarch64; ldr x17, [x28, host_entry]; br x17);
        if let Some(native) = &self.native {
            let (entry, prefix) = (native.entry, native.prefix);
            let pending = self.code.new_dynamic_label();
            let pending_offset = NativeControl::PENDING as u32;
            // Dispatcher has published this owner and restored the canonical
            // live bank. Never merge the source alias recovery layout here.
            self.checkpoint_raw(Pc::Guest(entry_pc), 0, false);
            self.code.dynamic_label(prefix);
            self.code.push_u32(0xd503_24df); // hint #38 / BTI jc, target of BR.
            // x16 is the dispatcher's Control. Only this thread's signal handler
            // sets pending, so program order already orders the plain load.
            dynasm!(self.code; .arch aarch64;
                ldr x16, [x16, pending_offset]; ldr w16, [x16];
                cbnz w16, =>pending; b =>entry; =>pending);
            // Frame.pc already contains the captured destination; preserve it
            // and the sticky pending word, then let shim_leave save the full bank.
            self.constant(17, ExitKind::Jump.encode(0));
            self.store64(17, Frame::EXIT);
            dynasm!(self.code; .arch aarch64; b =>stop);
        }
    }
}
