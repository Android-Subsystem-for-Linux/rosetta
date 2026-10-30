//! x87 乘法的精确 64×64 位尾数与指数合成。
use super::*;

impl Compiler {
    pub(super) fn x87_multiply(&mut self, labels: &ArithmeticLabels) {
        self.x87_multiply_special(labels);
        self.code.dynamic_label(labels.finite);
        self.x87_arithmetic_normalize_pair();
        dynasm!(self.code; .arch aarch64;
            fmov x18, d17;
            fmov x23, d19;
            add x18, x18, x23;
            fmov x23, d16;
            fmov x25, d18;
            umulh x17, x23, x25;
            mul x16, x23, x25
        );
        let normalized = self.code.new_dynamic_label();
        let ready = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            tbnz x17, 63, =>normalized;
            adds x16, x16, x16;
            adc x17, x17, x17;
            b =>ready;
            =>normalized;
            add x18, x18, 1;
            =>ready;
            fmov x25, d22;
            fmov x26, d23;
            eor x26, x26, x25;
            b =>labels.finish
        );
    }

    fn x87_multiply_special(&mut self, labels: &ArithmeticLabels) {
        let left_inf = self.code.new_dynamic_label();
        let right_inf = self.code.new_dynamic_label();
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
            b.eq =>zero;
            cmp x26, 1;
            b.eq =>zero;
            b =>labels.finite;
            =>left_inf;
            cmp x26, 1;
            b.eq =>invalid;
            b =>infinity;
            =>right_inf;
            cmp x25, 1;
            b.eq =>invalid;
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
}
