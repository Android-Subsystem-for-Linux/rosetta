//! x64 寄存器/内存移位和按需延迟标志。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_shift(
        &mut self,
        instruction: &Instruction,
        kind: ShiftKind,
        destination: Operand,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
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
            // 立即数计数在编译时取模；为零时本指令不改写标志，32 位目的仍清高半部。
            let count = count & Self::x64_count_mask(width);
            if count == 0 {
                self.x64_zero_extend_word(destination, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                return Ok(());
            }
            self.constant(20, count);
        } else {
            let count = self.read(count, 16)?;
            let mask = Self::x64_count_mask(width) as u32;
            dynasm!(self.code; .arch aarch64; and w16, W(count), mask);
            self.x64_zero_count(instruction, 16, Some(destination), width, done)?;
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
        let done = self.code.new_dynamic_label();
        let mask = if width == Width::Double { 63 } else { 31 };
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(());
            }
            dynasm!(self.code; .arch aarch64; mov x23, x16);
            // 用 w24 承载移位计数、x25 承载读入值，避让 Soft-MMU 占用的 x16/x17。
            let count = self.read(count, 24)?;
            dynasm!(self.code; .arch aarch64; and w24, W(count), mask; mov x16, x23);
            self.x64_soft_mmu_load_ea(
                instruction,
                width,
                25,
                preserve,
                Pc::Guest(instruction.pc),
                preserve,
            );
            self.zero_condition(24, false, false, done);
            dynasm!(self.code; .arch aarch64; mov w20, w24; mov x19, x25);
            self.x64_shift_value(kind, width);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_soft_mmu_store_ea(
                instruction,
                width,
                21,
                preserve,
                Pc::Guest(instruction.next_pc()),
                0,
            );
            self.code.dynamic_label(done);
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            return Ok(());
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        // x16 在零计数分支前承载计数，不能提前覆盖 x20 的旧延迟记录。
        let count = self.read(count, 16)?;
        dynasm!(self.code; .arch aarch64; and w16, W(count), mask);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.emit_load(width, 17, 23);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.zero_condition(16, false, false, done);
        dynasm!(self.code; .arch aarch64; mov w20, w16; mov x19, x17);
        self.x64_shift_value(kind, width);
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(instruction, width.bits() / 8, true);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.emit_store(width, 21, 23);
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
        // LSLV/LSRV/ASRV 按 32/64 取模，与 x86 的 5/6 位计数截断相同；计数为零时
        // W 形式仍清高半部。窄宽度先取出值，最多 31 位的移位在 32 位内完成。
        let mut variable = 17;
        let immediate = match count {
            Value::Immediate(value) => {
                let value = value & Self::x64_count_mask(width);
                if value == 0 {
                    return self.x64_zero_extend_word(destination, width);
                }
                Some(value as u32)
            }
            Value::Register(register) => {
                variable = self.read(Value::Register(register), 17)?;
                None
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
                dynasm!(self.code; .arch aarch64; lslv X(value), X(value), X(variable))
            }
            (ShiftKind::Left, None, false) => {
                dynasm!(self.code; .arch aarch64; lslv W(value), W(value), W(variable))
            }
            (ShiftKind::Right, Some(count), true) => {
                dynasm!(self.code; .arch aarch64; lsr X(value), X(value), count)
            }
            (ShiftKind::Right, Some(count), false) => {
                dynasm!(self.code; .arch aarch64; lsr W(value), W(value), count)
            }
            (ShiftKind::Right, None, true) => {
                dynasm!(self.code; .arch aarch64; lsrv X(value), X(value), X(variable))
            }
            (ShiftKind::Right, None, false) => {
                dynasm!(self.code; .arch aarch64; lsrv W(value), W(value), W(variable))
            }
            (ShiftKind::Arithmetic, Some(count), true) => {
                dynasm!(self.code; .arch aarch64; asr X(value), X(value), count)
            }
            (ShiftKind::Arithmetic, Some(count), false) => {
                dynasm!(self.code; .arch aarch64; asr W(value), W(value), count)
            }
            (ShiftKind::Arithmetic, None, true) => {
                dynasm!(self.code; .arch aarch64; asrv X(value), X(value), X(variable))
            }
            (ShiftKind::Arithmetic, None, false) => {
                dynasm!(self.code; .arch aarch64; asrv W(value), W(value), W(variable))
            }
        }
        if narrow {
            self.write(destination, 16, width)?;
        }
        Ok(())
    }

    /// 计数为零时跳到 `done` 且不改标志。32 位寄存器目的在该路径上仍写回低半部并
    /// 清高半部（同 Box64 与硬件），这条写入就是零计数路径的提交指令。
    pub(super) fn x64_zero_count(
        &mut self,
        instruction: &Instruction,
        count: u8,
        destination: Option<Register>,
        width: Width,
        done: DynamicLabel,
    ) -> Result<(), CompileError> {
        let Some(destination) = destination.filter(|_| width == Width::Word) else {
            self.zero_condition(count, false, false, done);
            return Ok(());
        };
        let work = self.code.new_dynamic_label();
        self.zero_condition(count, false, true, work);
        self.x64_zero_extend_word(destination, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>work);
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        Ok(())
    }

    pub(super) fn x64_zero_extend_word(
        &mut self,
        destination: Register,
        width: Width,
    ) -> Result<(), CompileError> {
        if width == Width::Word {
            let value = self.read(Value::Register(destination), 17)?;
            self.write(destination, value, Width::Word)?;
        }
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
