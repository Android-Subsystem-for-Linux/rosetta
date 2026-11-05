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
