//! x64 SHLD/SHRD：双操作数移位、定义域边界和独立延迟标志。
use super::*;
use crate::backend::control::range::ConditionalBranch;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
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
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(register)) => {
                let done = self.code.new_dynamic_label();
                self.x64_double_shift_count(count, width, done)?;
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
                let layout = self.layout(Layout {
                    bindings: vec![Binding {
                        register,
                        location: Location::Frame(register),
                    }],
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.write(register, 21, width)?;
                self.code.dynamic_label(done);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            Operand::Memory(address) => {
                self.x64_double_shift_count_value(count, width)?;
                let source = self.read(Value::Register(source), 25)?;
                if source != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(source));
                }
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(());
                }
                dynasm!(self.code; .arch aarch64; mov x23, x16);
                let done = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w17, [x23]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w17, [x23]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x17, [x23]),
                    Width::Byte => unreachable!("validated double shift width"),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.zero_condition(24, false, false, done);
                dynasm!(self.code; .arch aarch64; mov x19, x17);
                self.x64_double_shift_value(kind, width);
                self.known_flags = None;
                dynasm!(self.code; .arch aarch64; mov x16, x23);
                self.x64_write_probe(instruction, width.bits() / 8, true);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Half => dynasm!(self.code; .arch aarch64; strh w21, [x23]),
                    Width::Word => dynasm!(self.code; .arch aarch64; str w21, [x23]),
                    Width::Double => dynasm!(self.code; .arch aarch64; str x21, [x23]),
                    Width::Byte => unreachable!("validated double shift width"),
                }
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.code.dynamic_label(done);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    fn x64_double_shift_count(
        &mut self,
        count: Value,
        width: Width,
        done: DynamicLabel,
    ) -> Result<(), CompileError> {
        self.x64_double_shift_count_value(count, width)?;
        self.zero_condition(24, false, false, done);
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
        self.constant(22, kind.flag_tag(width));
    }

    /// 给条件分派构造 SHLD/SHRD 的完整 RFLAGS，只使用 x16/x17。
    pub(in crate::backend) fn x64_double_shift_deferred_flags(&mut self) {
        let narrow = self.code.new_dynamic_label();
        let word = self.code.new_dynamic_label();
        let byte = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 4, false, narrow);
        self.x64_bit_condition(22, 3, false, word);
        self.x64_double_shift_flags_width(Width::Double);
        dynasm!(self.code; .arch aarch64; b =>done; =>word);
        self.x64_double_shift_flags_width(Width::Word);
        dynasm!(self.code; .arch aarch64; b =>done; =>narrow);
        self.x64_bit_condition(22, 3, false, byte);
        self.x64_double_shift_flags_width(Width::Half);
        dynasm!(self.code; .arch aarch64; b =>done; =>byte);
        self.x64_double_shift_flags_width(Width::Byte);
        self.code.dynamic_label(done);
    }

    fn x64_double_shift_flags_width(&mut self, width: Width) {
        let right = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 5, true, right);
        self.x64_double_shift_flags_kind(width, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>right);
        self.x64_double_shift_flags_kind(width, true);
        self.code.dynamic_label(done);
    }

    fn x64_double_shift_flags_kind(&mut self, width: Width, right: bool) {
        let bits = u32::from(width.bits());
        let no_overflow = self.code.new_dynamic_label();
        if right {
            dynasm!(self.code; .arch aarch64; and x17, x20, 0x3f; sub x17, x17, 1; lsrv x17, x19, x17; and x17, x17, 1; mov x16, x17);
        } else {
            dynasm!(self.code; .arch aarch64; and x17, x20, 0x3f; neg x17, x17; add x17, x17, bits; lsrv x17, x19, x17; and x17, x17, 1; mov x16, x17);
        }
        dynasm!(self.code; .arch aarch64; and x17, x20, 0x3f; cmp x17, 1);
        self.conditional_branch(ConditionalBranch::Flags(1), no_overflow);
        let sign = 1u64 << (bits - 1);
        dynasm!(self.code; .arch aarch64; eor x17, x19, x21; and x17, x17, sign; lsr x17, x17, bits - 1; lsl x17, x17, 11; orr x16, x16, x17);
        self.code.dynamic_label(no_overflow);
        let mask = width.mask();
        dynasm!(self.code; .arch aarch64;
            eor x17, x21, x21, LSR 4;
            eor x17, x17, x17, LSR 2;
            eor x17, x17, x17, LSR 1;
            and x17, x17, 1;
            eor x17, x17, 1;
            lsl x17, x17, 2;
            orr x16, x16, x17
        );
        if width == Width::Double {
            dynasm!(self.code; .arch aarch64; cmp x21, 0; cset x17, eq);
        } else {
            dynasm!(self.code; .arch aarch64; and x17, x21, mask; cmp x17, 0; cset x17, eq);
        }
        dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x16, x16, x17; lsr x17, x21, bits - 1; and x17, x17, 1; lsl x17, x17, 7; orr x16, x16, x17);
    }
}
