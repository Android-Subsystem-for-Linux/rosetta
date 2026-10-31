//! x64 near 控制转移：完整目标与精确提交，CALL/RET 使用真实 guest 栈。
mod atomic;
pub(in crate::backend) use atomic::AtomicResume;
mod bit_test;
mod bitcount;
mod bmi;
mod byteswap;
mod carry;
mod cmpxchg16b;
mod cmpxchg8b;
mod commit;
mod compare_string;
mod cpuid;
mod crc32;
mod direction;
mod divide;
mod double_shift;
mod fx;
mod memory;
mod mmx;
mod multiply;
mod mulx;
mod permute;
mod rotate;
mod select;
mod shift;
mod shiftx;
mod signfill;
mod stack;
mod string;
mod string_compare;
mod tsc;
mod unary;
mod x87;
mod xsave;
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
    pub(in crate::backend) fn x64_jump(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<(), CompileError> {
        if let Operand::Value(Value::Immediate(address)) = target {
            let canonical = self
                .x64_address_width
                .expect("validated x64 target")
                .is_canonical(address);
            return self.exit(
                if canonical {
                    ExitKind::Jump
                } else {
                    ExitKind::X64GeneralProtection
                },
                Value::Immediate(if canonical { address } else { instruction.pc }),
                instruction.length,
            );
        }
        if !self.x64_capture_target(instruction, target)? {
            return Ok(());
        }
        self.x64_canonical(instruction, ExitKind::X64GeneralProtection);
        self.store64(16, Frame::PC);
        self.exit_saved(ExitKind::Jump, instruction.length, None);
        Ok(())
    }

    pub(in crate::backend) fn x64_call(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported("x64 CALL in non-x64 source"));
        }
        let width = self.x64_address_width.expect("validated x64 target");
        if let Operand::Value(Value::Immediate(address)) = target
            && !width.is_canonical(address)
        {
            return self.exit(
                ExitKind::X64GeneralProtection,
                Value::Immediate(instruction.pc),
                instruction.length,
            );
        }
        let constant = match target {
            Operand::Value(Value::Immediate(address)) => Some(address),
            _ => None,
        };
        if !self.x64_capture_target(instruction, target)? {
            return Ok(());
        }
        if constant.is_none() {
            self.x64_canonical(instruction, ExitKind::X64GeneralProtection);
        }
        // Frame.pc 在 STR 成功以前只是内部暂存；恢复仍返回原 CALL。
        self.store64(16, Frame::PC);
        self.x64_stack_address(instruction, 4, true, 8);
        self.x64_stack_write_probe(instruction, 8);
        self.guest_constant(17, instruction.next_pc());
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        dynasm!(self.code; .arch aarch64; str x17, [x16]);
        self.x64_commit_stack(Location::GuestAddress(16));
        self.x64_write_barrier();
        dynasm!(self.code; .arch aarch64; sub x4, x16, x27);
        self.checkpoint(Pc::Target, 0, false);
        self.exit_saved(ExitKind::Call, instruction.length, constant);
        Ok(())
    }

    fn x64_capture_target(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<bool, CompileError> {
        match target {
            Operand::Value(Value::Immediate(value)) => {
                self.guest_constant(16, value);
            }
            Operand::Value(value) => {
                let register = self.read(value, 16)?;
                if register != 16 {
                    // 包括 CALL RSP：压栈前必须捕获旧 x4。
                    self.code
                        .push_u32(0xaa00_03f0 | (u32::from(register) << 16));
                }
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, 8)? {
                    return Ok(false);
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                // Rn/Rt 分离：真实 abort 不允许破坏任何 guest 输入。
                dynasm!(self.code; .arch aarch64; ldr x17, [x16]);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                self.x64_read_barrier();
                dynasm!(self.code; .arch aarch64; mov x16, x17);
            }
        }
        Ok(true)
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
        self.x64_memory_range(instruction, ExitKind::X64StackFault, 8);
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        dynasm!(self.code; .arch aarch64; ldr x17, [x16]);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.x64_read_barrier();
        dynasm!(self.code; .arch aarch64; mov x16, x17);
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
        self.exit_saved(ExitKind::Return, instruction.length, None);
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

    pub(in crate::backend) fn x64_fault_label(
        &mut self,
        instruction: &Instruction,
        kind: ExitKind,
    ) -> DynamicLabel {
        if let Some((label, ..)) = self.x64_faults.iter().find(|(_, pc, _, fault, layout)| {
            *pc == instruction.pc && *fault == kind && *layout == self.active_layout
        }) {
            return *label;
        }
        let label = self.code.new_dynamic_label();
        self.x64_faults.push((
            label,
            instruction.pc,
            instruction.length,
            kind,
            self.active_layout,
        ));
        label
    }

    pub(in crate::backend) fn finish_x64_faults(&mut self) -> Result<(), CompileError> {
        for (label, pc, length, kind, layout_id) in std::mem::take(&mut self.x64_faults) {
            let (fault_flags, fpcr, saved_vectors) = self
                .layouts
                .iter()
                .find_map(|(layout, &id)| {
                    (id == layout_id).then_some((
                        layout.fault_flags,
                        layout.fpcr,
                        layout.saved_vectors,
                    ))
                })
                .expect("fault label has a published recovery layout");
            self.checkpoint(Pc::Guest(pc), layout_id, false);
            self.code.dynamic_label(label);
            if let Some(register) = fault_flags {
                self.store64(register, Frame::FLAGS);
                for register in 19..23 {
                    self.load64(register, Frame::DEFERRED + u32::from(register - 19) * 8);
                }
                self.checkpoint(Pc::Guest(pc), 0, false);
            }
            if let Some(location) = fpcr {
                let Location::Hardware(register) = location else {
                    return Err(CompileError::Unsupported("x64 fault FPCR location"));
                };
                self.code.push_u32(0xd51b_4400 | u32::from(register));
            }
            for index in 0..32u8 {
                if saved_vectors & (1 << index) != 0 {
                    self.vector_frame_access(index, index, true);
                }
            }
            self.exit(kind, Value::Immediate(pc), length)?;
        }
        Ok(())
    }
}
