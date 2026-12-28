//! x64 SHLD/SHRD：双操作数移位、定义域边界和独立延迟标志。
use super::*;
use crate::backend::control::range::ConditionalBranch;

impl Compiler {
    pub(in crate::backend) fn x64_double_shift(
        &mut self,
        instruction: &Instruction,
        kind: DoubleShiftKind,
        destination: Operand,
        source: Register,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        if width == Width::Byte {
            return Err(CompileError::Unsupported("x64 SHLD/SHRD byte width"));
        }
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(register)) => {
                let done = self.code.new_dynamic_label();
                self.x64_double_shift_count_value(count, width)?;
                self.x64_zero_count(instruction, 24, Some(register), width, done)?;
                let source = self.read(Value::Register(source), 25)?;
                if source != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(source));
                }
                let destination_value = self.read(Value::Register(register), 19)?;
                if destination_value != 19 {
                    dynasm!(self.code; .arch aarch64; mov x19, X(destination_value));
                }
                self.x64_double_shift_value(kind, width);
                self.known_flags = None;
                self.x64_commit(instruction, &[(register, 21, width)])?;
                self.code.dynamic_label(done);
            }
            Operand::Memory(address) => {
                self.x64_double_shift_count_value(count, width)?;
                let source = self.read(Value::Register(source), 25)?;
                if source != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(source));
                }
                let done = self.code.new_dynamic_label();
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        return Ok(());
                    }
                    dynasm!(self.code; .arch aarch64; mov x23, x16);
                    // 避让 Soft-MMU 占用的 x17，读入空闲的 x26。
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        26,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                    self.zero_condition(24, false, false, done);
                    dynasm!(self.code; .arch aarch64; mov x19, x26);
                    self.x64_double_shift_value(kind, width);
                    self.known_flags = None;
                    dynasm!(self.code; .arch aarch64; mov x16, x23);
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        width,
                        21,
                        preserve,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(());
                    }
                    dynasm!(self.code; .arch aarch64; mov x23, x16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_load(width, 17, 23);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                    self.zero_condition(24, false, false, done);
                    dynasm!(self.code; .arch aarch64; mov x19, x17);
                    self.x64_double_shift_value(kind, width);
                    self.known_flags = None;
                    dynasm!(self.code; .arch aarch64; mov x16, x23);
                    self.x64_write_probe(instruction, width.bits() / 8, true);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_store(width, 21, 23);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
                self.code.dynamic_label(done);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    /// x24 保存夹取到位宽的有效计数；大于位宽的 x86 未定义域也取位宽。
    fn x64_double_shift_count_value(
        &mut self,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let count = self.read(count, 24)?;
        let mask = if width == Width::Double { 63 } else { 31 };
        let bits = u32::from(width.bits());
        let clamped = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w24, W(count), mask; cmp w24, bits);
        self.conditional_branch(ConditionalBranch::Flags(9), clamped);
        dynasm!(self.code; .arch aarch64; mov w24, bits);
        self.code.dynamic_label(clamped);
        Ok(())
    }

    fn x64_double_shift_value(&mut self, kind: DoubleShiftKind, width: Width) {
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask; and x25, x25, mask);
        }
        let bits = u32::from(width.bits());
        let source_only = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x20, x24; cmp x24, bits);
        self.conditional_branch(ConditionalBranch::Flags(0), source_only);
        match kind {
            DoubleShiftKind::Left => {
                self.constant(16, u64::from(bits));
                dynasm!(self.code; .arch aarch64; sub x16, x16, x24; lsrv x17, x25, x16; lslv x21, x19, x24; orr x21, x21, x17);
            }
            DoubleShiftKind::Right => {
                self.constant(16, u64::from(bits));
                dynasm!(self.code; .arch aarch64; sub x16, x16, x24; lslv x17, x25, x16; lsrv x21, x19, x24; orr x21, x21, x17);
            }
        }
        dynasm!(self.code; .arch aarch64; b =>done; =>source_only; mov x21, x25);
        self.code.dynamic_label(done);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
        self.deferred_tag(kind.flag_tag(width));
    }
}
