//! x64 ROL/ROR/RCL/RCR：独立延迟记录保留旧标志，并精确提交目的。
use super::*;
use crate::backend::control::range::ConditionalBranch;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_rotate(
        &mut self,
        instruction: &Instruction,
        kind: RotateKind,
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
        let done = self.code.new_dynamic_label();
        self.x64_rotate_count_value(kind, count, width)?;
        self.zero_condition(25, false, false, done);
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
        self.known_flags = None;
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: destination,
                location: Location::Frame(destination),
            }],
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.write(destination, 21, width)?;
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w17, [x23]),
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh w17, [x23]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr w17, [x23]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr x17, [x23]),
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
        // 零计数仍已完成地址检查和真实读取，但 x19 必须保留旧记录。
        self.zero_condition(25, false, false, done);
        if matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight) {
            self.zero_condition(24, false, false, done);
        }
        dynasm!(self.code; .arch aarch64; mov x19, x17);
        self.x64_rotate_pack(kind, width);
        self.x64_rotate_value(kind, width);
        self.known_flags = None;
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(instruction, width.bits() / 8, true);
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; strb w21, [x23]),
            Width::Half => dynasm!(self.code; .arch aarch64; strh w21, [x23]),
            Width::Word => dynasm!(self.code; .arch aarch64; str w21, [x23]),
            Width::Double => dynasm!(self.code; .arch aarch64; str x21, [x23]),
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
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
        if let Some(binary) = self.known_flags {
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
        dynasm!(self.code; .arch aarch64;
            lsr x17, x16, 30;
            and x17, x17, 1;
            lsl x17, x17, 6;
            orr x26, x26, x17;
            lsr x17, x16, 31;
            lsl x17, x17, 7;
            orr x26, x26, x17;
            eor x17, x21, x21, LSR 4;
            eor x17, x17, x17, LSR 2;
            eor x17, x17, x17, LSR 1;
            and x17, x17, 1;
            eor x17, x17, 1;
            lsl x17, x17, 2;
            orr x26, x26, x17
        );
        if matches!(binary, Binary::Add | Binary::Sub) {
            dynasm!(self.code; .arch aarch64;
                eor x17, x19, x20;
                eor x17, x17, x21;
                and x17, x17, 0x10;
                orr x26, x26, x17
            );
        }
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
        dynasm!(self.code; .arch aarch64; and w16, w22, 7; cmp w16, 6);
        self.conditional_branch(ConditionalBranch::Flags(0), clear);
        dynasm!(self.code; .arch aarch64; cmp w16, 7);
        self.conditional_branch(ConditionalBranch::Flags(0), clear);
        dynasm!(self.code; .arch aarch64; cmp w16, 3);
        self.conditional_branch(ConditionalBranch::Flags(2), clear);
        dynasm!(self.code; .arch aarch64;
            eor x16, x19, x20;
            eor x16, x16, x21;
            and x16, x16, 0x10;
            orr x26, x26, x16;
            b =>done;
            =>rotate
        );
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
        self.constant(22, kind.flag_tag(width));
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

    /// 给条件分派构造完整的逻辑 RFLAGS；只使用 x16/x17，保留捕获调用者的暂存值。
    pub(in crate::backend) fn x64_rotate_deferred_flags(&mut self) {
        let narrow = self.code.new_dynamic_label();
        let word = self.code.new_dynamic_label();
        let byte = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 4, false, narrow);
        self.x64_bit_condition(22, 3, false, word);
        self.x64_rotate_flags_width(Width::Double);
        dynasm!(self.code; .arch aarch64; b =>done; =>word);
        self.x64_rotate_flags_width(Width::Word);
        dynasm!(self.code; .arch aarch64; b =>done; =>narrow);
        self.x64_bit_condition(22, 3, false, byte);
        self.x64_rotate_flags_width(Width::Half);
        dynasm!(self.code; .arch aarch64; b =>done; =>byte);
        self.x64_rotate_flags_width(Width::Byte);
        self.code.dynamic_label(done);
    }

    fn x64_rotate_flags_width(&mut self, width: Width) {
        let left = self.code.new_dynamic_label();
        let right = self.code.new_dynamic_label();
        let carry_left = self.code.new_dynamic_label();
        let carry_right = self.code.new_dynamic_label();
        let of_left = self.code.new_dynamic_label();
        let of_right = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let bits = u32::from(width.bits());
        self.constant(17, 0xd4);
        dynasm!(self.code; .arch aarch64; lsr x16, x20, 8; and x16, x16, x17);
        dynasm!(self.code; .arch aarch64; and w17, w22, 0x60; cmp w17, 0);
        self.conditional_branch(ConditionalBranch::Flags(0), left);
        dynasm!(self.code; .arch aarch64; cmp w17, 0x20);
        self.conditional_branch(ConditionalBranch::Flags(0), right);
        dynasm!(self.code; .arch aarch64; cmp w17, 0x40);
        self.conditional_branch(ConditionalBranch::Flags(0), carry_left);
        dynasm!(self.code; .arch aarch64; b =>carry_right; =>left; and x17, x21, 1; orr x16, x16, x17; b =>of_left; =>right);
        dynasm!(self.code; .arch aarch64; lsr x17, x21, bits - 1; and x17, x17, 1; orr x16, x16, x17; b =>of_right; =>carry_left);
        dynasm!(self.code; .arch aarch64;
            and x17, x20, 0x3f;
            neg x17, x17;
            add x17, x17, bits;
            lsrv x17, x19, x17;
            and x17, x17, 1;
            orr x16, x16, x17;
            b =>of_left;
            =>carry_right
        );
        dynasm!(self.code; .arch aarch64; and x17, x20, 0x3f; sub x17, x17, 1; lsrv x17, x19, x17; and x17, x17, 1; orr x16, x16, x17; b =>of_right);
        self.code.dynamic_label(of_left);
        self.x64_rotate_overflow(true, bits);
        dynasm!(self.code; .arch aarch64; b =>done);
        self.code.dynamic_label(of_right);
        self.x64_rotate_overflow(false, bits);
        self.code.dynamic_label(done);
    }

    fn x64_rotate_overflow(&mut self, left: bool, bits: u32) {
        let no_overflow = self.code.new_dynamic_label();
        self.x64_bit_condition(20, 6, false, no_overflow);
        if left {
            dynasm!(self.code; .arch aarch64; lsr x17, x21, bits - 1; eor x17, x17, x16; and x17, x17, 1);
        } else {
            dynasm!(self.code; .arch aarch64; lsr x17, x21, bits - 2; eor x17, x17, x17, LSR 1; and x17, x17, 1);
        }
        dynasm!(self.code; .arch aarch64; lsl x17, x17, 11; orr x16, x16, x17);
        self.code.dynamic_label(no_overflow);
    }
}
