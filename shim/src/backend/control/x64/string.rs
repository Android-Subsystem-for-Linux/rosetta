//! x64 MOVS/STOS/LODS：普通与 REP、DF、地址宽度和逐迭代精确提交。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_string(
        &mut self,
        instruction: &Instruction,
        kind: StringKind,
        repeat: bool,
        address32: bool,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let done = self.code.new_dynamic_label();
        let body = self.code.new_dynamic_label();
        if repeat {
            self.zero_condition(1, !address32, false, done);
        }
        self.x64_string_step(width);
        if kind == StringKind::Store {
            let source = self.read(Value::Register(Register::Gpr(0)), 23)?;
            if source != 23 {
                dynasm!(self.code; .arch aarch64; mov x23, X(source));
            }
        }
        // 字符串不改变 RFLAGS，但地址和循环辅助代码不保留原生 NZCV。
        self.known_flags = None;
        self.code.dynamic_label(body);
        self.x64_string_body(instruction, kind, repeat, address32, width, preserve)?;
        if repeat {
            self.zero_condition(1, !address32, true, body);
        }
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_string_step(&mut self, width: Width) {
        let forward = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.load64(16, Frame::FLAGS);
        dynasm!(self.code; .arch aarch64; and x16, x16, 0x400);
        self.zero_condition(16, true, false, forward);
        self.constant(25, 0u64.wrapping_sub(u64::from(width.bits() / 8)));
        dynasm!(self.code; .arch aarch64; b =>done; =>forward);
        self.constant(25, u64::from(width.bits() / 8));
        self.code.dynamic_label(done);
    }

    fn x64_string_body(
        &mut self,
        instruction: &Instruction,
        kind: StringKind,
        repeat: bool,
        address32: bool,
        width: Width,
        preserve: u32,
    ) -> Result<(), CompileError> {
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match kind {
            StringKind::Move => {
                if !self.x64_string_read(instruction, 6, width, address32, preserve, 23)? {
                    return Ok(());
                }
                if !self.x64_string_address(instruction, 7, width, address32)? {
                    return Ok(());
                }
                self.x64_write_probe(instruction, width.bits() / 8, true);
                self.x64_string_save_old(kind, repeat);
                let layout = self.x64_string_commit_layout(kind, repeat);
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.x64_string_advance(kind, repeat, address32);
                self.checkpoint(Pc::Guest(instruction.pc), layout, true);
                self.x64_string_store(width);
                self.x64_string_iterated(instruction, repeat);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
            StringKind::Store => {
                if !self.x64_string_address(instruction, 7, width, address32)? {
                    return Ok(());
                }
                self.x64_write_probe(instruction, width.bits() / 8, true);
                self.x64_string_save_old(kind, repeat);
                let layout = self.x64_string_commit_layout(kind, repeat);
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.x64_string_advance(kind, repeat, address32);
                self.checkpoint(Pc::Guest(instruction.pc), layout, true);
                self.x64_string_store(width);
                self.x64_string_iterated(instruction, repeat);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
            StringKind::Load => {
                if !self.x64_string_address(instruction, 6, width, address32)? {
                    return Ok(());
                }
                self.x64_string_save_old(kind, repeat);
                let layout = self.x64_string_commit_layout(kind, repeat);
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.x64_string_advance(kind, repeat, address32);
                self.checkpoint(Pc::Guest(instruction.pc), layout, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w23, [x16]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w23, [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w23, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x23, [x16]),
                }
                self.write(Register::Gpr(0), 23, width)?;
                self.x64_string_iterated(instruction, repeat);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
        }
        Ok(())
    }

    /// 一次迭代已提交。REP 的回边与剩余迭代仍属于本指令：在此打断时从
    /// REP 的 PC 以已推进的 RCX/RSI/RDI 继续，计数为零时重新执行即结束。
    fn x64_string_iterated(&mut self, instruction: &Instruction, repeat: bool) {
        let pc = if repeat {
            instruction.pc
        } else {
            instruction.next_pc()
        };
        self.checkpoint(Pc::Guest(pc), 0, false);
    }

    pub(in crate::backend) fn x64_string_address(
        &mut self,
        instruction: &Instruction,
        base: u8,
        width: Width,
        address32: bool,
    ) -> Result<bool, CompileError> {
        self.x64_memory_address(
            instruction,
            Address {
                base: Value::Register(Register::Gpr(base)),
                index: None,
                displacement: 0,
                address32,
                segment: None,
            },
            width.bits() / 8,
        )
    }

    fn x64_string_read(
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

    fn x64_string_store(&mut self, width: Width) {
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; strb w23, [x16]),
            Width::Half => dynasm!(self.code; .arch aarch64; strh w23, [x16]),
            Width::Word => dynasm!(self.code; .arch aarch64; str w23, [x16]),
            Width::Double => dynasm!(self.code; .arch aarch64; str x23, [x16]),
        }
    }

    fn x64_string_advance(&mut self, kind: StringKind, repeat: bool, address32: bool) {
        let pointers: &[u8] = match kind {
            StringKind::Move => &[6, 7],
            StringKind::Store => &[7],
            StringKind::Load => &[6],
        };
        for &pointer in pointers {
            if address32 {
                dynasm!(self.code; .arch aarch64; add W(pointer), W(pointer), w25);
            } else {
                dynasm!(self.code; .arch aarch64; add X(pointer), X(pointer), x25);
            }
        }
        if repeat {
            if address32 {
                dynasm!(self.code; .arch aarch64; sub w1, w1, 1);
            } else {
                dynasm!(self.code; .arch aarch64; sub x1, x1, 1);
            }
        }
    }

    fn x64_string_save_old(&mut self, kind: StringKind, repeat: bool) {
        match kind {
            StringKind::Move => dynasm!(self.code; .arch aarch64; mov x24, x6; mov x26, x7),
            StringKind::Store => dynasm!(self.code; .arch aarch64; mov x26, x7),
            StringKind::Load => dynasm!(self.code; .arch aarch64; mov x24, x6; mov x26, x0),
        }
        if repeat {
            dynasm!(self.code; .arch aarch64; mov x17, x1);
        }
    }

    fn x64_string_commit_layout(&mut self, kind: StringKind, repeat: bool) -> u32 {
        let mut bindings = Vec::new();
        for (register, location) in match kind {
            StringKind::Move => &[(6, 24), (7, 26)][..],
            StringKind::Store => &[(7, 26)][..],
            StringKind::Load => &[(6, 24), (0, 26)][..],
        } {
            bindings.push(Binding {
                register: Register::Gpr(*register),
                location: Location::Hardware(*location),
            });
        }
        if repeat {
            bindings.push(Binding {
                register: Register::Gpr(1),
                location: Location::Hardware(17),
            });
        }
        self.layout(Layout {
            bindings,
            preserve_deferred: true,
            ..Layout::default()
        })
    }
}
