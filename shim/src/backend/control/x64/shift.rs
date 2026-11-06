//! x64 寄存器/内存移位和按需延迟标志。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
#[expect(
    clippy::identity_op,
    reason = "dynasm immediate operands generate constant arithmetic"
)]
impl Compiler {
    pub(in crate::backend) fn x64_shift(
        &mut self,
        instruction: &Instruction,
        kind: ShiftKind,
        destination: Operand,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(register)) => {
                self.x64_shift_register(instruction, kind, register, count, width)?;
            }
            Operand::Memory(address) => {
                self.x64_shift_memory(instruction, kind, address, count, width, preserve)?;
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    fn x64_shift_register(
        &mut self,
        instruction: &Instruction,
        kind: ShiftKind,
        destination: Register,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.x64_flags_dead {
            return self.x64_shift_dead(kind, destination, count, width);
        }
        let done = self.code.new_dynamic_label();
        if let Value::Immediate(count) = count {
            // 立即数计数在编译时取模；为零时本指令不改写目的与标志。
            let count = count & if width == Width::Double { 63 } else { 31 };
            if count == 0 {
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                return Ok(());
            }
            self.constant(20, count);
        } else {
            self.x64_shift_count(count, width, done)?;
            dynasm!(self.code; .arch aarch64; mov w20, w16);
        }
        let left = self.read(Value::Register(destination), 19)?;
        if left != 19 {
            dynasm!(self.code; .arch aarch64; mov x19, X(left));
        }
        self.x64_shift_value(kind, width);
        self.write(destination, 21, width)?;
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_shift_memory(
        &mut self,
        instruction: &Instruction,
        kind: ShiftKind,
        address: Address,
        count: Value,
        width: Width,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        let done = self.code.new_dynamic_label();
        // x16 在零计数分支前承载计数，不能提前覆盖 x20 的旧延迟记录。
        let count = self.read(count, 16)?;
        let mask = if width == Width::Double { 63 } else { 31 };
        dynasm!(self.code; .arch aarch64; and w16, W(count), mask);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w17, [x23]),
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh w17, [x23]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr w17, [x23]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr x17, [x23]),
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.zero_condition(16, false, false, done);
        dynasm!(self.code; .arch aarch64; mov w20, w16; mov x19, x17);
        self.x64_shift_value(kind, width);
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(instruction, width.bits() / 8, true);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; strb w21, [x23]),
            Width::Half => dynasm!(self.code; .arch aarch64; strh w21, [x23]),
            Width::Word => dynasm!(self.code; .arch aarch64; str w21, [x23]),
            Width::Double => dynasm!(self.code; .arch aarch64; str x21, [x23]),
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        // 零计数仍已完成地址检查和读取，但不写回，也保留旧延迟记录。
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    /// 标志已死：直接移位目的。目的写入是最后一条指令，中断后重放整条指令即可。
    fn x64_shift_dead(
        &mut self,
        kind: ShiftKind,
        destination: Register,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let Register::Gpr(target) = destination else {
            return Err(CompileError::Register);
        };
        let count_mask = match width {
            Width::Byte => 7,
            Width::Half => 15,
            Width::Word => 31,
            Width::Double => 63,
        };
        let (immediate, done) = match count {
            Value::Immediate(value) => {
                let value = value & count_mask;
                if value == 0 {
                    return Ok(());
                }
                (Some(value as u32), None)
            }
            Value::Register(register) => {
                let register = self.read(Value::Register(register), 17)?;
                dynasm!(self.code; .arch aarch64; and w17, W(register), count_mask as u32);
                let done = self.code.new_dynamic_label();
                self.zero_condition(17, false, false, done);
                (None, Some(done))
            }
            _ => return Err(CompileError::Register),
        };
        let narrow = matches!(width, Width::Byte | Width::Half);
        let value = if narrow {
            match kind {
                ShiftKind::Arithmetic if width == Width::Byte => {
                    dynasm!(self.code; .arch aarch64; sxtb w16, W(target));
                }
                ShiftKind::Arithmetic => {
                    dynasm!(self.code; .arch aarch64; sxth w16, W(target));
                }
                _ => {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x16, X(target), mask);
                }
            }
            16
        } else {
            target
        };
        let wide = width == Width::Double;
        match (kind, immediate, wide) {
            (ShiftKind::Left, Some(count), true) => {
                dynasm!(self.code; .arch aarch64; lsl X(value), X(value), count)
            }
            (ShiftKind::Left, Some(count), false) => {
                dynasm!(self.code; .arch aarch64; lsl W(value), W(value), count)
            }
            (ShiftKind::Left, None, true) => {
                dynasm!(self.code; .arch aarch64; lslv X(value), X(value), x17)
            }
            (ShiftKind::Left, None, false) => {
                dynasm!(self.code; .arch aarch64; lslv W(value), W(value), w17)
            }
            (ShiftKind::Right, Some(count), true) => {
                dynasm!(self.code; .arch aarch64; lsr X(value), X(value), count)
            }
            (ShiftKind::Right, Some(count), false) => {
                dynasm!(self.code; .arch aarch64; lsr W(value), W(value), count)
            }
            (ShiftKind::Right, None, true) => {
                dynasm!(self.code; .arch aarch64; lsrv X(value), X(value), x17)
            }
            (ShiftKind::Right, None, false) => {
                dynasm!(self.code; .arch aarch64; lsrv W(value), W(value), w17)
            }
            (ShiftKind::Arithmetic, Some(count), true) => {
                dynasm!(self.code; .arch aarch64; asr X(value), X(value), count)
            }
            (ShiftKind::Arithmetic, Some(count), false) => {
                dynasm!(self.code; .arch aarch64; asr W(value), W(value), count)
            }
            (ShiftKind::Arithmetic, None, true) => {
                dynasm!(self.code; .arch aarch64; asrv X(value), X(value), x17)
            }
            (ShiftKind::Arithmetic, None, false) => {
                dynasm!(self.code; .arch aarch64; asrv W(value), W(value), w17)
            }
        }
        if narrow {
            self.write(destination, 16, width)?;
        }
        if let Some(done) = done {
            self.code.dynamic_label(done);
        }
        Ok(())
    }

    fn x64_shift_count(
        &mut self,
        count: Value,
        width: Width,
        zero: DynamicLabel,
    ) -> Result<(), CompileError> {
        let count = self.read(count, 16)?;
        let mask = if width == Width::Double { 63 } else { 31 };
        dynasm!(self.code; .arch aarch64; and w16, W(count), mask);
        self.zero_condition(16, false, false, zero);
        Ok(())
    }

    fn x64_shift_value(&mut self, kind: ShiftKind, width: Width) {
        match kind {
            ShiftKind::Left => {
                dynasm!(self.code; .arch aarch64; lslv x21, x19, x20);
            }
            ShiftKind::Right => {
                if width == Width::Double {
                    dynasm!(self.code; .arch aarch64; lsrv x21, x19, x20);
                } else {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x16, x19, mask; lsrv x21, x16, x20);
                }
            }
            ShiftKind::Arithmetic => {
                if width == Width::Double {
                    dynasm!(self.code; .arch aarch64; asrv x21, x19, x20);
                } else {
                    let bits = width.bits();
                    dynasm!(self.code; .arch aarch64; sbfx x16, x19, 0, u32::from(bits); asrv x21, x16, x20);
                }
            }
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
        self.deferred_tag(kind.flag_tag(width));
        self.known_shift = Some(width);
        self.known_flags = None;
    }
}
