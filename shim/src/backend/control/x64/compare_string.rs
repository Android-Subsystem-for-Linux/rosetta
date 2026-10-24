//! x64 CMPS/SCAS：REPE/REPNE 提前终止和逐比较精确提交。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_compare_string(
        &mut self,
        instruction: &Instruction,
        kind: CompareStringKind,
        repeat: Option<CompareRepeat>,
        address32: bool,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let done = self.code.new_dynamic_label();
        let first = self.code.new_dynamic_label();
        let body = self.code.new_dynamic_label();
        if repeat.is_some() {
            self.zero_condition(1, !address32, false, done);
        }
        self.x64_string_step(width);
        self.known_flags = None;
        self.code.dynamic_label(first);
        // 第一次比较允许入口存在延迟记录；提交后 tag=0，后续只走物化路径。
        self.x64_compare_string_body(instruction, kind, repeat, address32, width, preserve, true)?;
        if let Some(mode) = repeat {
            self.zero_condition(1, !address32, false, done);
            self.condition(
                Condition::X64(if mode == CompareRepeat::Equal { 4 } else { 5 }),
                body,
            )?;
            dynasm!(self.code; .arch aarch64; b =>done);
            self.code.dynamic_label(body);
            self.x64_compare_string_body(
                instruction,
                kind,
                repeat,
                address32,
                width,
                preserve,
                false,
            )?;
            self.zero_condition(1, !address32, false, done);
            self.condition(
                Condition::X64(if mode == CompareRepeat::Equal { 4 } else { 5 }),
                body,
            )?;
        }
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "比较迭代需要独立的译码、地址宽度、恢复布局与首迭代状态"
    )]
    fn x64_compare_string_body(
        &mut self,
        instruction: &Instruction,
        kind: CompareStringKind,
        repeat: Option<CompareRepeat>,
        address32: bool,
        width: Width,
        preserve: u32,
        first: bool,
    ) -> Result<(), CompileError> {
        let recovery = if first {
            preserve
        } else {
            self.layout(Layout::default())
        };
        self.checkpoint(Pc::Guest(instruction.pc), recovery, false);
        if kind == CompareStringKind::Scan {
            let accumulator = self.read(Value::Register(Register::Gpr(0)), 23)?;
            if accumulator != 23 {
                dynasm!(self.code; .arch aarch64; mov x23, X(accumulator));
            }
            if !self.x64_compare_string_read(instruction, 7, width, address32, recovery, 24)? {
                return Ok(());
            }
        } else {
            if !self.x64_compare_string_read(instruction, 6, width, address32, recovery, 23)? {
                return Ok(());
            }
            if !self.x64_compare_string_read(instruction, 7, width, address32, recovery, 24)? {
                return Ok(());
            }
        }
        self.x64_compare_string_value(width);
        self.checkpoint(Pc::Guest(instruction.pc), recovery, false);
        self.x64_compare_string_save_old(kind, repeat);
        let layout = self.x64_compare_string_commit_layout(kind, repeat, first);
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.x64_compare_string_advance(kind, repeat, address32);
        // 先清内部暂存，再写新 flags 并进入下一条 PC；首个故障由入口记录恢复，
        // 后续则直接接受零记录和新 flags。
        dynasm!(self.code; .arch aarch64; mov x19, xzr; mov x20, xzr; mov x21, xzr; mov x22, xzr);
        self.store64(16, Frame::FLAGS);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_compare_string_read(
        &mut self,
        instruction: &Instruction,
        base: u8,
        width: Width,
        address32: bool,
        preserve: u32,
        destination: u8,
    ) -> Result<bool, CompileError> {
        if !self.x64_string_address(instruction, base, width, address32)? {
            return Ok(false);
        }
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(destination), [x16]),
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(destination), [x16]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr W(destination), [x16]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr X(destination), [x16]),
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
        Ok(true)
    }

    /// 在 x16 形成完整物化 RFLAGS，不覆盖入口的 x19–x22 延迟记录。
    fn x64_compare_string_value(&mut self, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x26, x23);
        if width == Width::Double {
            dynasm!(self.code; .arch aarch64; subs x21, x23, x24);
        } else if width == Width::Word {
            dynasm!(self.code; .arch aarch64; subs w21, w23, w24);
        } else {
            let shift = 32 - u32::from(width.bits());
            dynasm!(self.code; .arch aarch64; lsl w16, w23, shift; subs w21, w16, w24, LSL shift; lsr w21, w21, shift);
        }
        self.load64(17, Frame::FLAGS);
        self.constant(16, 0x8d5);
        dynasm!(self.code; .arch aarch64; bic x17, x17, x16);
        self.code.push_u32(0xd53b_4210); // MRS X16, NZCV.
        dynasm!(self.code; .arch aarch64;
            lsr x23, x16, 29;
            eor x23, x23, 1;
            and x23, x23, 1;
            orr x17, x17, x23;
            lsr x23, x16, 30;
            and x23, x23, 1;
            lsl x23, x23, 6;
            orr x17, x17, x23;
            lsr x23, x16, 31;
            lsl x23, x23, 7;
            orr x17, x17, x23;
            lsr x23, x16, 28;
            and x23, x23, 1;
            lsl x23, x23, 11;
            orr x17, x17, x23
        );
        dynasm!(self.code; .arch aarch64; eor x23, x26, x24; eor x23, x23, x21; and x23, x23, 0x10; orr x17, x17, x23);
        dynasm!(self.code; .arch aarch64;
            eor x23, x21, x21, LSR 4;
            eor x23, x23, x23, LSR 2;
            eor x23, x23, x23, LSR 1;
            and x23, x23, 1;
            eor x23, x23, 1;
            lsl x23, x23, 2;
            orr x17, x17, x23;
            mov x16, x17
        );
    }

    fn x64_compare_string_save_old(
        &mut self,
        kind: CompareStringKind,
        repeat: Option<CompareRepeat>,
    ) {
        match kind {
            CompareStringKind::Compare => {
                dynasm!(self.code; .arch aarch64; mov x24, x6; mov x26, x7)
            }
            CompareStringKind::Scan => dynasm!(self.code; .arch aarch64; mov x26, x7),
        }
        if repeat.is_some() {
            dynasm!(self.code; .arch aarch64; mov x17, x1);
        }
    }

    fn x64_compare_string_commit_layout(
        &mut self,
        kind: CompareStringKind,
        repeat: Option<CompareRepeat>,
        first: bool,
    ) -> u32 {
        let mut bindings = Vec::new();
        for (register, location) in match kind {
            CompareStringKind::Compare => &[(6, 24), (7, 26)][..],
            CompareStringKind::Scan => &[(7, 26)][..],
        } {
            bindings.push(Binding {
                register: Register::Gpr(*register),
                location: Location::Hardware(*location),
            });
        }
        if repeat.is_some() {
            bindings.push(Binding {
                register: Register::Gpr(1),
                location: Location::Hardware(17),
            });
        }
        self.layout(Layout {
            bindings,
            preserve_deferred: first,
            ..Layout::default()
        })
    }

    fn x64_compare_string_advance(
        &mut self,
        kind: CompareStringKind,
        repeat: Option<CompareRepeat>,
        address32: bool,
    ) {
        let pointers: &[u8] = match kind {
            CompareStringKind::Compare => &[6, 7],
            CompareStringKind::Scan => &[7],
        };
        for &pointer in pointers {
            if address32 {
                dynasm!(self.code; .arch aarch64; add W(pointer), W(pointer), w25);
            } else {
                dynasm!(self.code; .arch aarch64; add X(pointer), X(pointer), x25);
            }
        }
        if repeat.is_some() {
            if address32 {
                dynasm!(self.code; .arch aarch64; sub w1, w1, 1);
            } else {
                dynasm!(self.code; .arch aarch64; sub x1, x1, 1);
            }
        }
    }
}
