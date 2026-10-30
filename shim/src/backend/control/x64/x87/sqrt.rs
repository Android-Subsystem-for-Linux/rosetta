//! FSQRT 的 256 位逐位开方与精确余数。
use super::arithmetic::ArithmeticLabels;
use super::*;

impl Compiler {
    pub(super) fn x87_sqrt(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        let labels = ArithmeticLabels {
            finite: self.code.new_dynamic_label(),
            finish: self.code.new_dynamic_label(),
            commit: self.code.new_dynamic_label(),
        };
        self.x87_read_stack(0);
        dynasm!(self.code; .arch aarch64; fmov d16, x17; fmov d17, x18);
        self.x87_arithmetic_class();
        self.x87_sqrt_special(&labels);
        self.code.dynamic_label(labels.finite);
        dynasm!(self.code; .arch aarch64; fmov x17, d16; fmov x18, d17);
        self.x87_arithmetic_normalize();
        self.x87_sqrt_radicand();
        self.x87_sqrt_bits();
        dynasm!(self.code; .arch aarch64;
            orr x23, x23, x25;
            orr x23, x23, x26;
            cmp x23, 0;
            cset x23, ne;
            fmov x16, d22;
            orr x16, x16, x23;
            fmov x17, d23;
            fmov x18, d20;
            fmov x24, d21;
            mov x26, xzr;
            b =>labels.finish
        );
        self.x87_arithmetic_round(&labels);
        self.code.dynamic_label(labels.commit);
        self.x87_tag_from_value();
        self.x87_apply_exceptions(instruction);
        self.x87_arithmetic_condition();
        self.x87_write_stack(instruction, 0, false);
        Ok(())
    }

    fn x87_sqrt_special(&mut self, labels: &ArithmeticLabels) {
        let no_nan = self.code.new_dynamic_label();
        let special = self.code.new_dynamic_label();
        let return_value = self.code.new_dynamic_label();
        let invalid = self.code.new_dynamic_label();
        self.x87_arithmetic_unary_nan(labels.commit, no_nan);
        self.code.dynamic_label(no_nan);
        dynasm!(self.code; .arch aarch64;
            cmp x25, 0;
            b.ne =>special;
            tbnz x18, 15, =>invalid;
            b =>labels.finite;
            =>special;
            cmp x25, 1;
            b.eq =>return_value;
            tbnz x18, 15, =>invalid;
            =>return_value;
            fmov x17, d16;
            fmov x18, d17;
            fmov d19, xzr;
            b =>labels.commit;
            =>invalid
        );
        self.x87_arithmetic_invalid(labels.commit);
    }

    fn x87_sqrt_radicand(&mut self) {
        let odd = self.code.new_dynamic_label();
        let initialized = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            tbnz x18, 0, =>odd;
            lsr x23, x17, 1;
            lsl x25, x17, 63;
            fmov d16, x23;
            fmov d17, x25;
            b =>initialized;
            =>odd;
            fmov d16, x17;
            fmov d17, xzr;
            sub x18, x18, 1;
            =>initialized;
            fmov d18, xzr;
            fmov d19, xzr;
            asr x18, x18, 1;
            fmov d20, x18;
            fmov d21, x24;
            fmov d22, xzr;
            fmov d23, xzr;
            mov x23, xzr;
            mov x25, xzr;
            mov x26, xzr;
            mov x24, 128
        );
    }

    fn x87_sqrt_bits(&mut self) {
        let loop_label = self.code.new_dynamic_label();
        self.code.dynamic_label(loop_label);
        self.x87_sqrt_next_bits();
        self.x87_sqrt_extend_remainder();
        dynasm!(self.code; .arch aarch64;
            fmov x16, d22;
            fmov x17, d23;
            adds x16, x16, x16;
            adc x17, x17, x17;
            fmov d22, x16;
            fmov d23, x17
        );
        self.x87_sqrt_trial();
        dynasm!(self.code; .arch aarch64; subs x24, x24, 1; b.ne =>loop_label);
    }

    fn x87_sqrt_next_bits(&mut self) {
        dynasm!(self.code; .arch aarch64;
            mov x18, xzr;
            fmov x16, d19;
            lsr x17, x16, 62;
            lsl x16, x16, 2;
            orr x16, x16, x18;
            fmov d19, x16;
            mov x18, x17;
            fmov x16, d18;
            lsr x17, x16, 62;
            lsl x16, x16, 2;
            orr x16, x16, x18;
            fmov d18, x16;
            mov x18, x17;
            fmov x16, d17;
            lsr x17, x16, 62;
            lsl x16, x16, 2;
            orr x16, x16, x18;
            fmov d17, x16;
            mov x18, x17;
            fmov x16, d16;
            lsr x17, x16, 62;
            lsl x16, x16, 2;
            orr x16, x16, x18;
            fmov d16, x16;
            mov x18, x17
        );
    }

    fn x87_sqrt_extend_remainder(&mut self) {
        dynasm!(self.code; .arch aarch64;
            lsr x16, x23, 62;
            lsr x17, x25, 62;
            lsl x23, x23, 2;
            orr x23, x23, x18;
            lsl x25, x25, 2;
            orr x25, x25, x16;
            lsl x26, x26, 2;
            orr x26, x26, x17
        );
    }

    fn x87_sqrt_trial(&mut self) {
        let subtract = self.code.new_dynamic_label();
        let next = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            fmov x16, d22;
            fmov x17, d23;
            lsl x18, x16, 1;
            orr x18, x18, 1;
            lsr x16, x16, 63;
            lsl x17, x17, 1;
            orr x17, x17, x16;
            fmov x16, d23;
            lsr x16, x16, 63;
            cmp x26, x16;
            b.hi =>subtract;
            b.lo =>next;
            cmp x25, x17;
            b.hi =>subtract;
            b.lo =>next;
            cmp x23, x18;
            b.lo =>next;
            =>subtract;
            subs x23, x23, x18;
            sbc x25, x25, x17;
            sbc x26, x26, x16;
            fmov x16, d22;
            orr x16, x16, 1;
            fmov d22, x16;
            =>next
        );
    }
}
