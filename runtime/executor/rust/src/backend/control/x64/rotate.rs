//! x64 ROL/ROR/RCL/RCR：独立延迟记录保留旧标志，并精确提交目的。
use super::*;
use crate::backend::KnownFlags;
use crate::backend::control::range::ConditionalBranch;

impl Compiler {
    pub(in crate::backend) fn x64_rotate(
        &mut self,
        instruction: &Instruction,
        kind: RotateKind,
        destination: Operand,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(register)) => {
                self.x64_rotate_register(instruction, kind, register, count, width)
            }
            Operand::Memory(address) => {
                self.x64_rotate_memory(instruction, kind, address, count, width, preserve)
            }
            _ => Err(CompileError::Register),
        }
    }

    fn x64_rotate_register(
        &mut self,
        instruction: &Instruction,
        kind: RotateKind,
        destination: Register,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.x64_flags_dead {
            return self.x64_rotate_dead(kind, destination, count, width);
        }
        let done = self.code.new_dynamic_label();
        self.x64_rotate_count_value(kind, count, width)?;
        self.x64_zero_count(instruction, 25, Some(destination), width, done)?;
        if matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight) {
            self.zero_condition(24, false, false, done);
        }
        self.x64_rotate_capture(kind)?;
        let source = self.read(Value::Register(destination), 19)?;
        if source != 19 {
            dynasm!(self.code; .arch aarch64; mov x19, X(source));
        }
        self.x64_rotate_pack(kind, width);
        self.x64_rotate_value(kind, width);
        self.known_plain_rotate = matches!(kind, RotateKind::Left | RotateKind::Right);
        self.known_flags = None;
        self.x64_commit(instruction, &[(destination, 21, width)])?;
        self.code.dynamic_label(done);
        Ok(())
    }

    /// CF/OF 已死的普通旋转只改目的。RORV 按 32/64 取模，与 x86 的计数截断一致，
    /// 计数为零时 W 形式仍清高半部；窄宽度先把值复制满 32 位，任意计数的 32 位旋转
    /// 都等价于按原宽度旋转。向左旋转取反计数后用 ROR。
    fn x64_rotate_dead(
        &mut self,
        kind: RotateKind,
        destination: Register,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let Register::Gpr(target) = destination else {
            return Err(CompileError::Register);
        };
        let bits = u64::from(width.bits());
        let mut variable = 17;
        let right = match count {
            Value::Immediate(value) => {
                let amount = (value & Self::x64_count_mask(width)) % bits;
                if amount == 0 {
                    return self.x64_zero_extend_word(destination, width);
                }
                Some(if kind == RotateKind::Left {
                    bits - amount
                } else {
                    amount
                } as u32)
            }
            Value::Register(register) => {
                variable = self.read(Value::Register(register), 17)?;
                if kind == RotateKind::Left {
                    dynasm!(self.code; .arch aarch64; neg w17, W(variable));
                    variable = 17;
                }
                None
            }
            _ => return Err(CompileError::Register),
        };
        let value = match width {
            Width::Byte => {
                dynasm!(self.code; .arch aarch64;
                    and w16, W(target), 0xff;
                    orr w16, w16, w16, LSL 8;
                    orr w16, w16, w16, LSL 16
                );
                16
            }
            Width::Half => {
                dynasm!(self.code; .arch aarch64;
                    and w16, W(target), 0xffff;
                    orr w16, w16, w16, LSL 16
                );
                16
            }
            Width::Word | Width::Double => target,
        };
        match (width, right) {
            (Width::Double, Some(right)) => {
                dynasm!(self.code; .arch aarch64; ror X(value), X(value), right)
            }
            (Width::Double, None) => {
                dynasm!(self.code; .arch aarch64; rorv X(value), X(value), X(variable))
            }
            (_, Some(right)) => {
                dynasm!(self.code; .arch aarch64; ror W(value), W(value), right % 32)
            }
            (_, None) => dynasm!(self.code; .arch aarch64; rorv W(value), W(value), W(variable)),
        }
        if value != target {
            self.write(destination, value, width)?;
        }
        Ok(())
    }

    fn x64_rotate_memory(
        &mut self,
        instruction: &Instruction,
        kind: RotateKind,
        address: Address,
        count: Value,
        width: Width,
        preserve: u32,
    ) -> Result<(), CompileError> {
        self.x64_rotate_count_value(kind, count, width)?;
        // 先用旧记录捕获标志，内存值只在确认活动旋转后进入 x19。
        self.x64_rotate_capture(kind)?;
        let done = self.code.new_dynamic_label();
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(());
            }
            dynasm!(self.code; .arch aarch64; mov x23, x16);
            // Soft-MMU 模式下影子关闭，x29 空闲，用以避让 x16/x17。
            self.x64_soft_mmu_load_ea(
                instruction,
                width,
                29,
                preserve,
                Pc::Guest(instruction.pc),
                preserve,
            );
            // 零计数仍已完成地址检查和真实读取，但 x19 必须保留旧记录。
            self.zero_condition(25, false, false, done);
            if matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight) {
                self.zero_condition(24, false, false, done);
            }
            dynasm!(self.code; .arch aarch64; mov x19, x29);
            self.x64_rotate_pack(kind, width);
            self.x64_rotate_value(kind, width);
            self.known_plain_rotate = matches!(kind, RotateKind::Left | RotateKind::Right);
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
            // 零计数仍已完成地址检查和真实读取，但 x19 必须保留旧记录。
            self.zero_condition(25, false, false, done);
            if matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight) {
                self.zero_condition(24, false, false, done);
            }
            dynasm!(self.code; .arch aarch64; mov x19, x17);
            self.x64_rotate_pack(kind, width);
            self.x64_rotate_value(kind, width);
            self.known_plain_rotate = matches!(kind, RotateKind::Left | RotateKind::Right);
            self.known_flags = None;
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_write_probe(instruction, width.bits() / 8, true);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.emit_store(width, 21, 23);
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    /// x25 是掩码后的原始计数，x24 是用于结果的有效计数；均不改变 NZCV。
    fn x64_rotate_count_value(
        &mut self,
        kind: RotateKind,
        count: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let count = self.read(count, 24)?;
        let mask = if width == Width::Double { 63 } else { 31 };
        dynasm!(self.code; .arch aarch64; and w24, W(count), mask; mov w25, w24);
        let bits = u32::from(width.bits());
        match (kind, width) {
            (RotateKind::Left | RotateKind::Right, Width::Byte | Width::Half) => {
                dynasm!(self.code; .arch aarch64; and w24, w24, bits - 1)
            }
            (RotateKind::CarryLeft | RotateKind::CarryRight, Width::Byte | Width::Half) => {
                self.constant(16, u64::from(bits + 1));
                dynasm!(self.code; .arch aarch64; udiv w17, w24, w16; msub w24, w17, w16, w24)
            }
            _ => {}
        }
        Ok(())
    }

    /// 将旧 RFLAGS 中旋转仍需要的位捕获到 x26 的架构位位置。
    fn x64_rotate_capture(&mut self, kind: RotateKind) -> Result<(), CompileError> {
        if self.known_plain_rotate && matches!(kind, RotateKind::Left | RotateKind::Right) {
            dynasm!(self.code; .arch aarch64; lsr x26, x20, 8);
            return Ok(());
        }
        if let Some(width) = self.known_shift
            && matches!(kind, RotateKind::Left | RotateKind::Right)
        {
            self.x64_rotate_capture_shift(width, kind);
            return Ok(());
        }
        if let Some(KnownFlags::Arithmetic(binary)) = self.known_flags {
            self.x64_rotate_capture_known(binary, kind);
            return Ok(());
        }
        let deferred = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x26, xzr);
        self.zero_condition(22, true, true, deferred);
        self.load64(16, Frame::FLAGS);
        self.constant(17, 0xd5);
        dynasm!(self.code; .arch aarch64; and x26, x16, x17; b =>done; =>deferred);
        if matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight) {
            self.x64_rotate_capture_condition(2, 0)?;
        }
        self.x64_rotate_capture_condition(10, 2)?;
        self.x64_rotate_capture_condition(4, 6)?;
        self.x64_rotate_capture_condition(8, 7)?;
        self.x64_rotate_capture_auxiliary();
        self.code.dynamic_label(done);
        Ok(())
    }

    /// 普通移位的 PF/ZF/SF 由结果决定且 AF 为零，按位宽建立与逻辑运算相同的 NZCV。
    fn x64_rotate_capture_shift(&mut self, width: Width, kind: RotateKind) {
        match width {
            Width::Byte | Width::Half => {
                let shift = 32 - u32::from(width.bits());
                dynasm!(self.code; .arch aarch64; lsl w16, w21, shift; tst w16, w16);
            }
            Width::Word => dynasm!(self.code; .arch aarch64; tst w21, w21),
            Width::Double => dynasm!(self.code; .arch aarch64; tst x21, x21),
        }
        self.x64_rotate_capture_known(Binary::And, kind);
    }

    /// 直线 Binary 的原生 NZCV 仍有效时，不必展开四套通用旧记录分派。
    fn x64_rotate_capture_known(&mut self, binary: Binary, kind: RotateKind) {
        dynasm!(self.code; .arch aarch64; mov x26, xzr);
        self.code.push_u32(0xd53b_4210); // MRS X16, NZCV.
        if matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight) {
            match binary {
                Binary::Add => dynasm!(self.code; .arch aarch64;
                    lsr x17, x16, 29;
                    and x17, x17, 1;
                    orr x26, x26, x17
                ),
                Binary::Sub => dynasm!(self.code; .arch aarch64;
                    lsr x17, x16, 29;
                    eor x17, x17, 1;
                    and x17, x17, 1;
                    orr x26, x26, x17
                ),
                _ => {}
            }
        }
        self.x64_emit_zf_sf_from_nzcv(26, 17);
        self.x64_emit_pf_flag(26, 17);
        if matches!(binary, Binary::Add | Binary::Sub) {
            self.x64_emit_af_flag(26, 17, 19, 20);
        }
    }

    pub(super) fn x64_emit_zf_sf_from_nzcv(&mut self, dst: u8, scratch: u8) {
        dynasm!(self.code; .arch aarch64;
            lsr X(scratch), x16, 30;
            and XSP(scratch), X(scratch), 1;
            lsl X(scratch), X(scratch), 6;
            orr X(dst), X(dst), X(scratch);
            lsr X(scratch), x16, 31;
            lsl X(scratch), X(scratch), 7;
            orr X(dst), X(dst), X(scratch)
        );
    }

    pub(super) fn x64_emit_pf_flag(&mut self, dst: u8, scratch: u8) {
        dynasm!(self.code; .arch aarch64;
            eor X(scratch), x21, x21, LSR 4;
            eor X(scratch), X(scratch), X(scratch), LSR 2;
            eor X(scratch), X(scratch), X(scratch), LSR 1;
            and XSP(scratch), X(scratch), 1;
            eor XSP(scratch), X(scratch), 1;
            lsl X(scratch), X(scratch), 2;
            orr X(dst), X(dst), X(scratch)
        );
    }

    pub(super) fn x64_emit_af_flag(&mut self, dst: u8, scratch: u8, lhs: u8, rhs: u8) {
        dynasm!(self.code; .arch aarch64;
            eor X(scratch), X(lhs), X(rhs);
            eor X(scratch), X(scratch), x21;
            and XSP(scratch), X(scratch), 0x10;
            orr X(dst), X(dst), X(scratch)
        );
    }

    fn x64_rotate_capture_condition(&mut self, condition: u8, bit: u8) -> Result<(), CompileError> {
        let set = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.condition(Condition::X64(condition), set)?;
        dynasm!(self.code; .arch aarch64; b =>done; =>set);
        self.constant(16, 1u64 << bit);
        dynasm!(self.code; .arch aarch64; orr x26, x26, x16);
        self.code.dynamic_label(done);
        Ok(())
    }

    /// 旧延迟记录的 AF 不在条件码中；按产生它的记录族取回。
    fn x64_rotate_capture_auxiliary(&mut self) {
        let rotate = self.code.new_dynamic_label();
        let clear = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x200);
        self.zero_condition(16, false, true, rotate);
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x100);
        self.zero_condition(16, false, true, clear);
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x800);
        self.zero_condition(16, false, true, clear);
        dynasm!(self.code; .arch aarch64; and w16, w22, 7; cmp w16, 6);
        self.conditional_branch(ConditionalBranch::Flags(0), clear);
        dynasm!(self.code; .arch aarch64; cmp w16, 7);
        self.conditional_branch(ConditionalBranch::Flags(0), clear);
        dynasm!(self.code; .arch aarch64; cmp w16, 3);
        self.conditional_branch(ConditionalBranch::Flags(2), clear);
        self.x64_emit_af_flag(26, 16, 19, 20);
        dynasm!(self.code; .arch aarch64; b =>done; =>rotate);
        dynasm!(self.code; .arch aarch64; lsr x16, x20, 8; and x16, x16, 0x10; orr x26, x26, x16);
        self.code.dynamic_label(done);
        self.code.dynamic_label(clear);
    }

    /// x20 = 有效计数 | (原始计数==1)<<6 | 旧标志<<8；x25 留旧 CF。
    fn x64_rotate_pack(&mut self, kind: RotateKind, width: Width) {
        dynasm!(self.code; .arch aarch64;
            cmp x25, 1;
            cset x16, eq;
            lsl x16, x16, 6;
            and x20, x24, 0x3f;
            orr x20, x20, x16;
            and x25, x26, 1;
            lsl x26, x26, 8;
            orr x20, x20, x26
        );
        self.deferred_tag(kind.flag_tag(width));
    }

    fn x64_rotate_value(&mut self, kind: RotateKind, width: Width) {
        match kind {
            RotateKind::Left | RotateKind::Right => self.x64_rotate_plain_value(kind, width),
            RotateKind::CarryLeft | RotateKind::CarryRight => {
                self.x64_rotate_carry_value(kind, width)
            }
        }
    }

    fn x64_rotate_plain_value(&mut self, kind: RotateKind, width: Width) {
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64;
                and w17, w19, 0xff;
                orr w17, w17, w17, LSL 8;
                orr w17, w17, w17, LSL 16
            ),
            Width::Half => dynasm!(self.code; .arch aarch64;
                and w17, w19, 0xffff;
                orr w17, w17, w17, LSL 16
            ),
            Width::Word => dynasm!(self.code; .arch aarch64; mov w17, w19),
            Width::Double => dynasm!(self.code; .arch aarch64; mov x17, x19),
        }
        match (kind, width) {
            (RotateKind::Left, Width::Double) => dynasm!(self.code; .arch aarch64;
                mov x16, 64;
                sub x16, x16, x24;
                and x16, x16, 63;
                rorv x21, x17, x16
            ),
            (RotateKind::Left, _) => dynasm!(self.code; .arch aarch64;
                mov w16, 32;
                sub w16, w16, w24;
                and w16, w16, 31;
                rorv w21, w17, w16
            ),
            (RotateKind::Right, Width::Double) => {
                dynasm!(self.code; .arch aarch64; rorv x21, x17, x24)
            }
            (RotateKind::Right, _) => dynasm!(self.code; .arch aarch64; rorv w21, w17, w24),
            _ => unreachable!("plain rotate kind"),
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
    }

    fn x64_rotate_carry_value(&mut self, kind: RotateKind, width: Width) {
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask);
        }
        let skip_wrap = self.code.new_dynamic_label();
        let bits = u32::from(width.bits());
        match kind {
            RotateKind::CarryLeft => {
                dynasm!(self.code; .arch aarch64; lslv x21, x19, x24; cmp x24, 1);
                self.conditional_branch(ConditionalBranch::Flags(0), skip_wrap);
                self.constant(16, u64::from(bits + 1));
                dynasm!(self.code; .arch aarch64;
                    sub x16, x16, x24;
                    lsrv x17, x19, x16;
                    orr x21, x21, x17
                );
                self.code.dynamic_label(skip_wrap);
                dynasm!(self.code; .arch aarch64; sub x17, x24, 1; lslv x25, x25, x17; orr x21, x21, x25);
            }
            RotateKind::CarryRight => {
                dynasm!(self.code; .arch aarch64; lsrv x21, x19, x24; cmp x24, 1);
                self.conditional_branch(ConditionalBranch::Flags(0), skip_wrap);
                self.constant(16, u64::from(bits + 1));
                dynasm!(self.code; .arch aarch64;
                    sub x16, x16, x24;
                    lslv x17, x19, x16;
                    orr x21, x21, x17
                );
                self.code.dynamic_label(skip_wrap);
                self.constant(16, u64::from(bits));
                dynasm!(self.code; .arch aarch64; sub x16, x16, x24; lslv x25, x25, x16; orr x21, x21, x25);
            }
            _ => unreachable!("carry rotate kind"),
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
    }
}
