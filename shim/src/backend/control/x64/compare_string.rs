//! x64 CMPS/SCAS：REPE/REPNE 提前终止和逐比较精确提交。
use super::*;

#[derive(Clone, Copy)]
struct Iteration {
    kind: CompareStringKind,
    repeat: Option<CompareRepeat>,
    address32: bool,
    width: Width,
}

#[derive(Clone, Copy)]
struct Loop {
    body: DynamicLabel,
    done: DynamicLabel,
}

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
            fault_flags: repeat.map(|_| 19),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let labels = Loop {
            body: self.code.new_dynamic_label(),
            done: self.code.new_dynamic_label(),
        };
        if repeat.is_some() {
            self.zero_condition(1, !address32, false, labels.done);
        }
        self.x64_string_step(width);
        if repeat.is_some() {
            // x19 在整个 REP 内保存入口 flags；旧算术记录已由编译器写入 Frame。
            self.load64(19, Frame::FLAGS);
        }
        self.known_flags = None;
        // 第一次比较允许入口存在延迟记录；提交后 tag=0，后续只走物化路径。
        let iteration = Iteration {
            kind,
            repeat,
            address32,
            width,
        };
        self.x64_compare_string_body(instruction, iteration, preserve, true, labels)?;
        if repeat.is_some() {
            self.code.dynamic_label(labels.body);
            self.x64_compare_string_body(instruction, iteration, preserve, false, labels)?;
        }
        self.code.dynamic_label(labels.done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_compare_string_body(
        &mut self,
        instruction: &Instruction,
        iteration: Iteration,
        preserve: u32,
        first: bool,
        labels: Loop,
    ) -> Result<(), CompileError> {
        let Iteration {
            kind,
            repeat,
            address32,
            width,
        } = iteration;
        let recovery = if first {
            preserve
        } else {
            self.layout(Layout {
                fault_flags: repeat.map(|_| 19),
                ..Layout::default()
            })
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
        if let Some(mode) = repeat {
            // 提交前先判定是否终止：提交后的恢复 PC 取决于本次是不是最后一次迭代。
            let finish = self.code.new_dynamic_label();
            if address32 {
                dynasm!(self.code; .arch aarch64; sub w23, w1, 1);
            } else {
                dynasm!(self.code; .arch aarch64; sub x23, x1, 1);
            }
            self.zero_condition(23, !address32, false, finish);
            self.x64_bit_condition(16, 6, mode == CompareRepeat::NotEqual, finish);
            self.x64_compare_string_commit(kind, repeat, address32);
            // 回边仍属于本指令：在此打断时以已推进的计数与指针重新执行 REP。
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            dynasm!(self.code; .arch aarch64; b =>labels.body);
            self.code.dynamic_label(finish);
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        }
        self.x64_compare_string_commit(kind, repeat, address32);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        if first && repeat.is_some() {
            dynasm!(self.code; .arch aarch64; b =>labels.done);
        }
        Ok(())
    }

    fn x64_compare_string_commit(
        &mut self,
        kind: CompareStringKind,
        repeat: Option<CompareRepeat>,
        address32: bool,
    ) {
        self.x64_compare_string_advance(kind, repeat, address32);
        if repeat.is_none() {
            dynasm!(self.code; .arch aarch64; mov x19, xzr);
        }
        dynasm!(self.code; .arch aarch64; mov x20, xzr; mov x21, xzr; mov x22, xzr);
        self.store64(16, Frame::FLAGS);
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

    /// x16 接收新 RFLAGS，x21 暂存差值；提交前的记录由恢复布局从 Frame 取得。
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
