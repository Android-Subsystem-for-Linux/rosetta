//! x64 near CALL/RET：真实 guest 栈副作用与精确提交，目标不借用 A64 LR。
mod stack;
use crate::{
    backend::{CompileError, Compiler},
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(in crate::backend) fn x64_call(
        &mut self,
        instruction: &Instruction,
        target: ControlTarget,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported("x64 CALL in non-x64 source"));
        }
        let width = self.x64_address_width.expect("validated x64 target");
        let invalid = match target {
            ControlTarget::Value(Value::Immediate(address)) => !width.is_canonical(address),
            ControlTarget::Memory(address) => address.constant().is_some_and(|address| {
                !width.is_canonical(address) || !width.is_canonical(address.wrapping_add(7))
            }),
            _ => false,
        };
        if invalid {
            return self.exit(
                ExitKind::X64GeneralProtection,
                Value::Immediate(instruction.pc),
                instruction.length,
            );
        }
        self.x64_capture_target(instruction, target)?;
        if !matches!(target, ControlTarget::Value(Value::Immediate(_))) {
            self.x64_canonical(instruction, ExitKind::X64GeneralProtection);
        }
        // Frame.pc 在 STR 成功以前只是内部暂存；恢复仍返回原 CALL。
        self.store64(16, Frame::PC);
        dynasm!(self.code; .arch aarch64; sub x16, x4, 8);
        self.x64_memory_range(instruction, ExitKind::X64StackFault);
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        self.x64_stack_write_probe(instruction);
        self.constant(17, instruction.next_pc());
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        dynasm!(self.code; .arch aarch64; str x17, [x16]);
        self.x64_commit_stack(Location::GuestAddress(16));
        dynasm!(self.code; .arch aarch64; dmb ish; sub x4, x16, x27);
        self.checkpoint(Pc::Target, 0, false);
        self.exit_saved(ExitKind::Call, instruction.length);
        Ok(())
    }

    fn x64_capture_target(
        &mut self,
        instruction: &Instruction,
        target: ControlTarget,
    ) -> Result<(), CompileError> {
        match target {
            ControlTarget::Value(value) => {
                let register = self.read(value, 16)?;
                if register != 16 {
                    // 包括 CALL RSP：压栈前必须捕获旧 x4。
                    self.code
                        .push_u32(0xaa00_03f0 | (u32::from(register) << 16));
                }
            }
            ControlTarget::Memory(address) => {
                if let Some(address) = address.constant() {
                    self.constant(16, address);
                } else {
                    let base = self.read(address.base, 16)?;
                    self.address(address, base)?;
                    let fault = if address.segment.is_none()
                        && matches!(address.base, Value::Register(Register::Gpr(4 | 5)))
                    {
                        ExitKind::X64StackFault
                    } else {
                        ExitKind::X64GeneralProtection
                    };
                    self.x64_memory_range(instruction, fault);
                }
                dynasm!(self.code; .arch aarch64; add x16, x27, x16; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                // Rn/Rt 分离：真实 abort 不允许破坏任何 guest 输入。
                dynasm!(self.code; .arch aarch64; ldr x17, [x16]);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish; mov x16, x17);
            }
        }
        Ok(())
    }

    pub(in crate::backend) fn x64_return(
        &mut self,
        instruction: &Instruction,
        pop_bytes: u16,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported("x64 RET in non-x64 source"));
        }
        dynasm!(self.code; .arch aarch64; mov x16, x4);
        self.x64_memory_range(instruction, ExitKind::X64StackFault);
        dynasm!(self.code; .arch aarch64; add x16, x27, x16; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        dynasm!(self.code; .arch aarch64; ldr x17, [x16]);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        dynasm!(self.code; .arch aarch64; dmb ish; mov x16, x17);
        self.x64_canonical(instruction, ExitKind::X64GeneralProtection);
        self.store64(16, Frame::PC);
        let advance = u32::from(pop_bytes) + 8;
        if advance < 4096 {
            dynasm!(self.code; .arch aarch64; add x16, x4, advance);
        } else {
            self.constant(17, u64::from(advance));
            dynasm!(self.code; .arch aarch64; add x16, x4, x17);
        }
        self.x64_commit_stack(Location::Hardware(16));
        dynasm!(self.code; .arch aarch64; mov x4, x16);
        self.checkpoint(Pc::Target, 0, false);
        self.exit_saved(ExitKind::Return, instruction.length);
        Ok(())
    }

    fn x64_commit_stack(&mut self, location: Location) {
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(4),
                location,
            }],
            ..Layout::default()
        });
        self.checkpoint(Pc::Target, layout, false);
    }

    fn x64_fault_label(&mut self, instruction: &Instruction, kind: ExitKind) -> DynamicLabel {
        if let Some((label, ..)) = self
            .x64_faults
            .iter()
            .find(|(_, pc, _, fault)| *pc == instruction.pc && *fault == kind)
        {
            return *label;
        }
        let label = self.code.new_dynamic_label();
        self.x64_faults
            .push((label, instruction.pc, instruction.length, kind));
        label
    }

    /// x16 的高位必须是已声明 guest 线性地址位宽的符号扩展；不修改 NZCV。
    #[expect(
        clippy::identity_op,
        reason = "dynasm SBFX with a dynamic width expands the fixed zero lsb"
    )]
    fn x64_canonical(&mut self, instruction: &Instruction, kind: ExitKind) {
        let bits = u32::from(self.x64_address_width.expect("validated x64 target").bits());
        let fault = self.x64_fault_label(instruction, kind);
        dynasm!(self.code; .arch aarch64;
            sbfx x17, x16, 0, bits; eor x17, x17, x16);
        self.zero_condition(17, true, true, fault);
    }

    fn x64_memory_range(&mut self, instruction: &Instruction, kind: ExitKind) {
        self.x64_canonical(instruction, kind);
        let shift = u32::from(self.x64_address_width.expect("validated x64 target").bits() - 1);
        let fault = self.x64_fault_label(instruction, kind);
        // 两端都检查，覆盖跨越 canonical 空洞边界的未对齐八字节槽。
        dynasm!(self.code; .arch aarch64;
            add x17, x16, 7; asr x17, x17, shift;
            add x17, x17, 1; lsr x17, x17, 1);
        self.zero_condition(17, true, true, fault);
    }

    pub(in crate::backend) fn finish_x64_faults(&mut self) -> Result<(), CompileError> {
        for (label, pc, length, kind) in std::mem::take(&mut self.x64_faults) {
            self.checkpoint(Pc::Guest(pc), 0, false);
            self.code.dynamic_label(label);
            self.exit(kind, Value::Immediate(pc), length)?;
        }
        Ok(())
    }
}
