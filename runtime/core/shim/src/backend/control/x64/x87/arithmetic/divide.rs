//! x87 除法的 128 位商、余数粘滞位与特殊值。
use super::*;

impl Compiler {
    pub(super) fn x87_divide(&mut self, labels: &ArithmeticLabels) {
        self.x87_divide_special(labels);
        self.code.dynamic_label(labels.finite);
        self.x87_arithmetic_normalize_pair();
        dynasm!(self.code; .arch aarch64;
            fmov x23, d16;
            fmov x25, d18;
            fmov x18, d17;
            fmov x26, d19;
            sub x18, x18, x26;
            fmov d20, x24
        );
        self.x87_divide_quotient();
        dynasm!(self.code; .arch aarch64;
            fmov x24, d20;
            fmov x25, d22;
            fmov x26, d23;
            eor x26, x26, x25;
            b =>labels.finish
        );
    }

    fn x87_divide_special(&mut self, labels: &ArithmeticLabels) {
        let left_inf = self.code.new_dynamic_label();
        let right_inf = self.code.new_dynamic_label();
        let left_zero = self.code.new_dynamic_label();
        let divisor_zero = self.code.new_dynamic_label();
        let invalid = self.code.new_dynamic_label();
        let infinity = self.code.new_dynamic_label();
        let zero = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            fmov x25, d20;
            fmov x26, d21;
            cmp x25, 2;
            b.eq =>left_inf;
            cmp x26, 2;
            b.eq =>right_inf;
            cmp x25, 1;
            b.eq =>left_zero;
            cmp x26, 1;
            b.eq =>divisor_zero;
            b =>labels.finite;
            =>left_inf;
            cmp x26, 2;
            b.eq =>invalid;
            b =>infinity;
            =>right_inf;
            b =>zero;
            =>left_zero;
            cmp x26, 1;
            b.eq =>invalid;
            b =>zero;
            =>divisor_zero;
            orr x24, x24, 4;
            b =>infinity;
            =>invalid
        );
        self.x87_arithmetic_invalid(labels.commit);
        self.code.dynamic_label(zero);
        self.x87_arithmetic_xor_sign();
        self.x87_arithmetic_zero(labels.commit);
        self.code.dynamic_label(infinity);
        self.x87_arithmetic_xor_sign();
        self.x87_arithmetic_infinity(labels.commit);
    }

    fn x87_divide_quotient(&mut self) {
        let reversed = self.code.new_dynamic_label();
        let initialized = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            cmp x23, x25;
            b.lo =>reversed;
            sub x23, x23, x25;
            b =>initialized;
            =>reversed;
            lsl x23, x23, 1;
            sub x23, x23, x25;
            sub x18, x18, 1;
            =>initialized;
            mov x17, xzr;
            mov x16, 1;
            mov x24, 127
        );
        self.x87_divide_bits();
        dynasm!(self.code; .arch aarch64;
            cmp x23, 0;
            cset x23, ne;
            orr x16, x16, x23
        );
    }

    fn x87_divide_bits(&mut self) {
        let loop_label = self.code.new_dynamic_label();
        let subtract = self.code.new_dynamic_label();
        let next = self.code.new_dynamic_label();
        self.code.dynamic_label(loop_label);
        dynasm!(self.code; .arch aarch64;
            adds x16, x16, x16;
            adc x17, x17, x17;
            adds x23, x23, x23;
            b.cs =>subtract;
            cmp x23, x25;
            b.lo =>next;
            =>subtract;
            sub x23, x23, x25;
            orr x16, x16, 1;
            =>next;
            subs x24, x24, 1;
            b.ne =>loop_label
        );
    }
}
