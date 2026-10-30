//! x87 二元算术的操作数、特殊值和共享提交。
mod add;
mod divide;
mod multiply;
mod round;

use super::*;

pub(super) struct ArithmeticLabels {
    pub finite: DynamicLabel,
    pub finish: DynamicLabel,
    pub commit: DynamicLabel,
}

impl Compiler {
    pub(super) fn x87_binary(
        &mut self,
        instruction: &Instruction,
        kind: X87Binary,
        destination: u8,
        source: X87Source,
        pop: bool,
    ) -> Result<(), CompileError> {
        let labels = ArithmeticLabels {
            finite: self.code.new_dynamic_label(),
            finish: self.code.new_dynamic_label(),
            commit: self.code.new_dynamic_label(),
        };
        self.x87_arithmetic_capture(instruction, kind, destination, source)?;
        self.x87_arithmetic_classify();
        self.x87_arithmetic_nan(labels.commit);
        if matches!(kind, X87Binary::Subtract | X87Binary::ReverseSubtract) {
            dynasm!(self.code; .arch aarch64; fmov x25, d19; eor x25, x25, 0x8000; fmov d19, x25);
        }
        match kind {
            X87Binary::Add | X87Binary::Subtract | X87Binary::ReverseSubtract => {
                self.x87_add(&labels)
            }
            X87Binary::Multiply => self.x87_multiply(&labels),
            X87Binary::Divide | X87Binary::ReverseDivide => self.x87_divide(&labels),
        }
        self.x87_arithmetic_round(&labels);
        self.code.dynamic_label(labels.commit);
        self.x87_tag_from_value();
        self.x87_apply_exceptions(instruction);
        self.x87_arithmetic_condition();
        self.x87_write_stack(instruction, destination, pop);
        Ok(())
    }

    fn x87_arithmetic_capture(
        &mut self,
        instruction: &Instruction,
        kind: X87Binary,
        destination: u8,
        source: X87Source,
    ) -> Result<(), CompileError> {
        self.x87_read_stack(destination);
        dynasm!(self.code; .arch aarch64;
            fmov d16, x17;
            fmov d17, x18;
            fmov d20, x24
        );
        match source {
            X87Source::Stack(index) => self.x87_read_stack(index),
            X87Source::Memory { address, width } => {
                self.x87_load_memory(instruction, address, width)?
            }
            X87Source::IntegerMemory { address, width } => {
                self.x87_load_integer_memory(instruction, address, width)?
            }
            X87Source::Constant(_) => {
                return Err(CompileError::Unsupported("x87 arithmetic constant source"));
            }
        }
        dynasm!(self.code; .arch aarch64;
            fmov d18, x17;
            fmov d19, x18;
            fmov x25, d20;
            orr x24, x24, x25
        );
        if matches!(kind, X87Binary::ReverseSubtract | X87Binary::ReverseDivide) {
            dynasm!(self.code; .arch aarch64;
                fmov x16, d16;
                fmov x17, d18;
                fmov d16, x17;
                fmov d18, x16;
                fmov x16, d17;
                fmov x17, d19;
                fmov d17, x17;
                fmov d19, x16
            );
        }
        Ok(())
    }

    fn x87_arithmetic_classify(&mut self) {
        dynasm!(self.code; .arch aarch64; fmov x17, d16; fmov x18, d17);
        self.x87_arithmetic_class();
        dynasm!(self.code; .arch aarch64;
            fmov d20, x25;
            fmov x17, d18;
            fmov x18, d19
        );
        self.x87_arithmetic_class();
        dynasm!(self.code; .arch aarch64; fmov d21, x25);
    }

    // 类别：0 有限非零、1 零、2 无穷、3 QNaN、4 SNaN。
    pub(super) fn x87_arithmetic_class(&mut self) {
        let zero = self.code.new_dynamic_label();
        let special = self.code.new_dynamic_label();
        let nan = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            and x23, x18, 0x7fff;
            mov x25, xzr;
            cbnz x23, =>special;
            cbnz x17, =>done;
            =>zero;
            mov x25, 1;
            b =>done;
            =>special
        );
        self.constant(26, 0x7fff);
        dynasm!(self.code; .arch aarch64;
            cmp x23, x26;
            b.ne =>done;
            mov x25, 2;
            mov x26, 1;
            lsl x26, x26, 63;
            cmp x17, x26;
            b.eq =>done;
            =>nan;
            mov x25, 3;
            mov x26, 1;
            lsl x26, x26, 62;
            tst x17, x26;
            b.ne =>done;
            mov x25, 4;
            =>done
        );
    }

    fn x87_arithmetic_nan(&mut self, commit: DynamicLabel) {
        let no_nan = self.code.new_dynamic_label();
        let check_right = self.code.new_dynamic_label();
        let signal = self.code.new_dynamic_label();
        let choose = self.code.new_dynamic_label();
        let select_left = self.code.new_dynamic_label();
        let select_right = self.code.new_dynamic_label();
        let selected = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            fmov x25, d20;
            fmov x26, d21;
            cmp x25, 3;
            b.hs =>check_right;
            cmp x26, 3;
            b.lo =>no_nan;
            =>check_right;
            cmp x25, 4;
            b.eq =>signal;
            cmp x26, 4;
            b.ne =>choose;
            =>signal;
            orr x24, x24, 1;
            =>choose;
            cmp x25, 4;
            b.eq =>select_left;
            cmp x26, 4;
            b.eq =>select_right;
            cmp x25, 3;
            b.hs =>select_left;
            =>select_right;
            fmov x17, d18;
            fmov x18, d19;
            b =>selected;
            =>select_left;
            fmov x17, d16;
            fmov x18, d17;
            =>selected
        );
        self.constant(25, 1 << 62);
        dynasm!(self.code; .arch aarch64;
            orr x17, x17, x25;
            fmov d19, xzr;
            b =>commit;
            =>no_nan
        );
    }

    pub(super) fn x87_arithmetic_unary_nan(&mut self, commit: DynamicLabel, no_nan: DynamicLabel) {
        let quiet = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            cmp x25, 3;
            b.lo =>no_nan;
            cmp x25, 4;
            b.ne =>quiet;
            orr x24, x24, 1;
            =>quiet;
            fmov x17, d16;
            fmov x18, d17
        );
        self.constant(25, 1 << 62);
        dynasm!(self.code; .arch aarch64;
            orr x17, x17, x25;
            fmov d19, xzr;
            b =>commit
        );
    }

    pub(super) fn x87_arithmetic_normalize(&mut self) {
        let normal = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            lsr x26, x18, 15;
            and x23, x18, 0x7fff;
            cbnz x23, =>normal;
            orr x24, x24, 2;
            mov x23, 1;
            =>normal;
            clz x25, x17;
            lsl x17, x17, x25
        );
        self.constant(18, 16383);
        dynasm!(self.code; .arch aarch64;
            sub x18, x23, x18;
            sub x18, x18, x25;
            =>done
        );
        let _ = done;
    }

    fn x87_arithmetic_normalize_pair(&mut self) {
        dynasm!(self.code; .arch aarch64; fmov x17, d16; fmov x18, d17);
        self.x87_arithmetic_normalize();
        dynasm!(self.code; .arch aarch64;
            fmov d16, x17;
            fmov d17, x18;
            fmov d22, x26;
            fmov x17, d18;
            fmov x18, d19
        );
        self.x87_arithmetic_normalize();
        dynasm!(self.code; .arch aarch64;
            fmov d18, x17;
            fmov d19, x18;
            fmov d23, x26
        );
    }

    pub(super) fn x87_arithmetic_xor_sign(&mut self) {
        dynasm!(self.code; .arch aarch64;
            fmov x25, d17;
            fmov x26, d19;
            eor x26, x26, x25;
            lsr x26, x26, 15
        );
    }

    pub(super) fn x87_arithmetic_invalid(&mut self, commit: DynamicLabel) {
        self.constant(17, QNAN_LOW);
        self.constant(18, QNAN_HIGH);
        dynasm!(self.code; .arch aarch64; orr x24, x24, 1; fmov d19, xzr; b =>commit);
    }

    fn x87_arithmetic_infinity(&mut self, commit: DynamicLabel) {
        self.constant(17, 1 << 63);
        self.constant(25, 0x7fff);
        dynasm!(self.code; .arch aarch64;
            lsl x18, x26, 15;
            orr x18, x18, x25;
            fmov d19, xzr;
            b =>commit
        );
    }

    fn x87_arithmetic_zero(&mut self, commit: DynamicLabel) {
        dynasm!(self.code; .arch aarch64;
            mov x17, xzr;
            lsl x18, x26, 15;
            fmov d19, xzr;
            b =>commit
        );
    }

    pub(super) fn x87_arithmetic_condition(&mut self) {
        let done = self.code.new_dynamic_label();
        self.load64(23, Frame::X87_STATUS);
        self.constant(25, 1 << 25);
        dynasm!(self.code; .arch aarch64;
            bic x23, x23, x25;
            fmov x25, d19;
            cbz x25, =>done
        );
        self.constant(25, 1 << 25);
        dynasm!(self.code; .arch aarch64; orr x23, x23, x25; =>done);
        self.store64(23, Frame::X87_STATUS);
    }
}
