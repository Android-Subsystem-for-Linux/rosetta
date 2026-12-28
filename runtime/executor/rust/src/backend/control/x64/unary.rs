//! 非锁定 NOT/NEG/INC/DEC：真实读改写、旧 CF 捕获与精确提交。
use super::*;
use crate::{backend::KnownFlags, recovery::X64FlagsResult};

impl Compiler {
    pub(in crate::backend) fn x64_unary(
        &mut self,
        instruction: &Instruction,
        kind: UnaryKind,
        destination: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.x64_flags_dead {
            return self.x64_unary_dead(kind, destination, width);
        }
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(register)) => {
                let source = self.read(Value::Register(register), 23)?;
                if source != 23 {
                    dynasm!(self.code; .arch aarch64; mov x23, X(source));
                }
                self.x64_unary_value(kind, width)?;
                let source = if kind == UnaryKind::Not { 23 } else { 21 };
                self.x64_commit(instruction, &[(register, source, width)])?;
                if kind == UnaryKind::Neg && matches!(width, Width::Word | Width::Double) {
                    self.known_flags = Some(KnownFlags::Arithmetic(Binary::Sub));
                }
            }
            Operand::Memory(address) => {
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        self.known_flags = None;
                        return Ok(());
                    }
                    dynasm!(self.code; .arch aarch64; mov x24, x16);
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        23,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                    self.x64_unary_value(kind, width)?;
                    dynasm!(self.code; .arch aarch64; mov x16, x24);
                    let source = if kind == UnaryKind::Not { 23 } else { 21 };
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        width,
                        source,
                        preserve,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                    return Ok(());
                }
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    self.known_flags = None;
                    return Ok(());
                }
                dynasm!(self.code; .arch aarch64; mov x24, x16);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                self.emit_load(width, 23, 24);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                self.x64_unary_value(kind, width)?;
                dynasm!(self.code; .arch aarch64; mov x16, x24);
                self.x64_write_probe(instruction, width.bits() / 8, true);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                let source = if kind == UnaryKind::Not { 23 } else { 21 };
                self.emit_store(width, source, 24);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    /// 标志已死：直接读改写目的，目的写入是最后一条指令，中断后重放整条指令。
    fn x64_unary_dead(
        &mut self,
        kind: UnaryKind,
        destination: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let Operand::Value(Value::Register(Register::Gpr(target))) = destination else {
            return Err(CompileError::Register);
        };
        let narrow = matches!(width, Width::Byte | Width::Half);
        let wide = width == Width::Double;
        let rd = if narrow { 16 } else { target };
        let word = match kind {
            UnaryKind::Inc | UnaryKind::Dec => {
                let base = match (kind, wide) {
                    (UnaryKind::Inc, true) => 0x9100_0000,
                    (UnaryKind::Inc, false) => 0x1100_0000,
                    (UnaryKind::Dec, true) => 0xd100_0000,
                    _ => 0x5100_0000,
                };
                base | (1 << 10) | (u32::from(target) << 5) | u32::from(rd)
            }
            UnaryKind::Neg => {
                let base = if wide { 0xcb00_03e0 } else { 0x4b00_03e0 };
                base | (u32::from(target) << 16) | u32::from(rd)
            }
            UnaryKind::Not => {
                let base = if wide { 0xaa20_03e0 } else { 0x2a20_03e0 };
                base | (u32::from(target) << 16) | u32::from(rd)
            }
        };
        self.code.push_u32(word);
        if narrow {
            self.write(Register::Gpr(target), 16, width)?;
        }
        Ok(())
    }

    /// 融合 32/64 位寄存器 INC/DEC（[`Self::x64_flags_fused`]）：直接发射 ADDS/SUBS #1
    /// 写目的并设 NZCV，不捕获旧 CF 也不写延迟记录；消费者链均不读 CF 且之后 CF 已死。
    pub(in crate::backend) fn x64_unary_nzcv(&mut self, instruction: &Instruction) -> Layout {
        let Operation::X64Unary {
            kind: kind @ (UnaryKind::Inc | UnaryKind::Dec),
            destination: Operand::Value(Value::Register(destination @ Register::Gpr(target))),
            width: width @ (Width::Word | Width::Double),
        } = instruction.operation
        else {
            unreachable!("validated fused INC/DEC");
        };
        let binary = if kind == UnaryKind::Inc {
            Binary::Add
        } else {
            Binary::Sub
        };
        let base = match (kind, width == Width::Double) {
            (UnaryKind::Inc, true) => 0xb100_0000,
            (UnaryKind::Inc, false) => 0x3100_0000,
            (UnaryKind::Dec, true) => 0xf100_0000,
            _ => 0x7100_0000,
        };
        self.code
            .push_u32(base | (1 << 10) | (u32::from(target) << 5) | u32::from(target));
        let rebuilt_layout = Layout {
            x64_flags: Some(Box::new(X64FlagsResult {
                kind: binary,
                width,
                result: Location::Frame(destination),
                right: Location::Constant(1),
            })),
            ..Layout::default()
        };
        self.known_flags = Some(KnownFlags::Arithmetic(binary));
        rebuilt_layout
    }

    fn x64_unary_value(&mut self, kind: UnaryKind, width: Width) -> Result<(), CompileError> {
        if kind == UnaryKind::Inc || kind == UnaryKind::Dec {
            self.x64_capture_carry()?;
        }
        match kind {
            UnaryKind::Not => {
                dynasm!(self.code; .arch aarch64; mvn x23, x23);
            }
            UnaryKind::Neg => {
                dynasm!(self.code; .arch aarch64; mov x19, xzr; mov x20, x23);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x20, x20, mask);
                }
                // 32/64 位以 NEGS 求值，NZCV 即 SUB 0,src；窄宽度的 NZCV 不对应。
                match width {
                    Width::Double => dynasm!(self.code; .arch aarch64; negs x21, x20),
                    Width::Word => dynasm!(self.code; .arch aarch64; negs w21, w20),
                    _ => dynasm!(self.code; .arch aarch64; neg x21, x20),
                }
                self.deferred_tag(Binary::Sub.flag_tag(width));
            }
            UnaryKind::Inc | UnaryKind::Dec => {
                dynasm!(self.code; .arch aarch64; mov x19, x23);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x19, x19, mask);
                }
                self.constant(20, 1);
                match kind {
                    UnaryKind::Inc => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
                    UnaryKind::Dec => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
                    _ => unreachable!(),
                }
                let binary = if kind == UnaryKind::Inc {
                    Binary::Add
                } else {
                    Binary::Sub
                };
                self.deferred_tag(binary.flag_tag(width) | 0x20);
                dynasm!(self.code; .arch aarch64; lsl x26, x26, 6; orr x22, x22, x26);
                self.known_preserved_carry = true;
            }
        }
        if kind != UnaryKind::Not && width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
        // NOT 保留原记录；其余形式建立新记录。地址/条件辅助代码可能改写 NZCV。
        self.known_flags = None;
        Ok(())
    }

    pub(in crate::backend) fn x64_capture_carry(&mut self) -> Result<(), CompileError> {
        match self.known_flags {
            Some(KnownFlags::FpCompare) => {
                // FCMP 之后 x86 CF=N|V，即 LT；条件分支在随机比较结果上频繁误预测。
                dynasm!(self.code; .arch aarch64; cset x26, lt);
                return Ok(());
            }
            Some(KnownFlags::Arithmetic(Binary::Add)) => {
                dynasm!(self.code; .arch aarch64; cset x26, cs);
                return Ok(());
            }
            Some(KnownFlags::Arithmetic(Binary::Sub)) => {
                // A64 SUBS 的 C 表示无借位；x86 CF 恰好相反。
                dynasm!(self.code; .arch aarch64; cset x26, cc);
                return Ok(());
            }
            Some(KnownFlags::Arithmetic(Binary::And | Binary::Or | Binary::Xor)) => {
                dynasm!(self.code; .arch aarch64; mov x26, xzr);
                return Ok(());
            }
            None if self.known_preserved_carry => {
                dynasm!(self.code; .arch aarch64; ubfx x26, x22, 6, 1);
                return Ok(());
            }
            None => {}
        }
        let set = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x26, xzr);
        self.condition(Condition::X64(2), set)?;
        dynasm!(self.code; .arch aarch64; b =>done; =>set; mov x26, 1);
        self.code.dynamic_label(done);
        Ok(())
    }
}
