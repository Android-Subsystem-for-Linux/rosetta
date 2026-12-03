//! x87 加减法的 128 位对齐、抵消与规格化。
use super::*;

impl Compiler {
    pub(super) fn x87_add(&mut self, labels: &ArithmeticLabels) {
        let round_left = self.code.new_dynamic_label();
        let round_right = self.code.new_dynamic_label();
        self.x87_add_special(labels, round_left, round_right);
        for right in [false, true] {
            self.code
                .dynamic_label(if right { round_right } else { round_left });
            if right {
                dynasm!(self.code; .arch aarch64; fmov x17, d18; fmov x18, d19);
            } else {
                dynasm!(self.code; .arch aarch64; fmov x17, d16; fmov x18, d17);
            }
            self.x87_arithmetic_normalize();
            dynasm!(self.code; .arch aarch64; mov x16, xzr; b =>labels.finish);
        }
        self.code.dynamic_label(labels.finite);
        self.x87_arithmetic_normalize_pair();
        dynasm!(self.code; .arch aarch64; fmov d20, x24);
        self.x87_add_order();
        self.x87_add_align();
        self.x87_add_magnitudes(labels);
    }

    fn x87_add_special(
        &mut self,
        labels: &ArithmeticLabels,
        round_left: DynamicLabel,
        round_right: DynamicLabel,
    ) {
        let left_inf = self.code.new_dynamic_label();
        let right_inf = self.code.new_dynamic_label();
        let left_zero = self.code.new_dynamic_label();
        let both_zero = self.code.new_dynamic_label();
        let return_left_inf = self.code.new_dynamic_label();
        let invalid = self.code.new_dynamic_label();
        let same_zero = self.code.new_dynamic_label();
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
            b.eq =>round_left;
            b =>labels.finite;
            =>left_inf;
            cmp x26, 2;
            b.ne =>return_left_inf;
            fmov x25, d17;
            fmov x26, d19;
            eor x25, x25, x26;
            tbnz x25, 15, =>invalid;
            b =>return_left_inf;
            =>right_inf;
            fmov x26, d19;
            lsr x26, x26, 15
        );
        self.x87_arithmetic_infinity(labels.commit);
        self.code.dynamic_label(return_left_inf);
        dynasm!(self.code; .arch aarch64; fmov x26, d17; lsr x26, x26, 15);
        self.x87_arithmetic_infinity(labels.commit);
        self.code.dynamic_label(invalid);
        self.x87_arithmetic_invalid(labels.commit);
        self.code.dynamic_label(left_zero);
        dynasm!(self.code; .arch aarch64;
            fmov x26, d21;
            cmp x26, 1;
            b.eq =>both_zero;
            b =>round_right;
            =>both_zero;
            fmov x25, d17;
            fmov x26, d19;
            eor x25, x25, x26;
            tbz x25, 15, =>same_zero
        );
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x26, x23, 10, 2;
            cmp x26, 1;
            cset x26, eq
        );
        self.x87_arithmetic_zero(labels.commit);
        self.code.dynamic_label(same_zero);
        dynasm!(self.code; .arch aarch64; fmov x26, d17; lsr x26, x26, 15);
        self.x87_arithmetic_zero(labels.commit);
    }

    fn x87_add_order(&mut self) {
        let ordered = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            fmov x17, d16;
            fmov x18, d17;
            fmov x23, d18;
            fmov x25, d19;
            cmp x18, x25;
            b.ge =>ordered;
            mov x26, x17;
            mov x17, x23;
            mov x23, x26;
            mov x26, x18;
            mov x18, x25;
            mov x25, x26;
            fmov x26, d22;
            fmov x24, d23;
            fmov d22, x24;
            fmov d23, x26;
            =>ordered;
            sub x25, x18, x25;
            fmov d17, x18;
            mov x16, xzr
        );
    }

    fn x87_add_align(&mut self) {
        let whole = self.code.new_dynamic_label();
        let beyond = self.code.new_dynamic_label();
        let discarded = self.code.new_dynamic_label();
        let exact = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            cbz x25, =>exact;
            cmp x25, 64;
            b.eq =>whole;
            b.hi =>beyond;
            mov x26, x23;
            mov x18, 64;
            sub x18, x18, x25;
            lsl x18, x26, x18;
            lsr x23, x26, x25;
            b =>done;
            =>whole;
            mov x18, x23;
            mov x23, xzr;
            b =>done;
            =>beyond;
            cmp x25, 128;
            b.hs =>discarded;
            mov x26, x23;
            sub x25, x25, 64;
            lsr x18, x26, x25;
            mov x23, 1;
            lsl x23, x23, x25;
            sub x23, x23, 1;
            and x23, x26, x23;
            cmp x23, 0;
            cset x23, ne;
            orr x18, x18, x23;
            mov x23, xzr;
            b =>done;
            =>discarded;
            mov x23, xzr;
            mov x18, 1;
            b =>done;
            =>exact;
            mov x18, xzr;
            =>done
        );
    }

    fn x87_add_magnitudes(&mut self, labels: &ArithmeticLabels) {
        let subtract = self.code.new_dynamic_label();
        let carry = self.code.new_dynamic_label();
        let larger = self.code.new_dynamic_label();
        let smaller = self.code.new_dynamic_label();
        let normalize = self.code.new_dynamic_label();
        let cancelled = self.code.new_dynamic_label();
        let ready = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            fmov x25, d22;
            fmov x26, d23;
            cmp x25, x26;
            b.ne =>subtract;
            adds x16, x16, x18;
            adcs x17, x17, x23;
            b.cs =>carry;
            b =>ready;
            =>subtract;
            cmp x17, x23;
            b.hi =>larger;
            b.lo =>smaller;
            cmp x16, x18;
            b.hi =>larger;
            b.lo =>smaller;
            b =>cancelled;
            =>larger;
            subs x16, x16, x18;
            sbc x17, x17, x23;
            b =>normalize;
            =>smaller;
            subs x16, x18, x16;
            sbc x17, x23, x17;
            fmov x25, d23;
            fmov d22, x25;
            =>normalize;
            orr x25, x17, x16;
            cbz x25, =>cancelled
        );
        self.x87_add_normalize(ready);
        self.x87_add_carry(ready, carry);
        self.x87_add_cancelled(labels.commit, cancelled);
        self.code.dynamic_label(ready);
        dynasm!(self.code; .arch aarch64;
            fmov x18, d17;
            fmov x24, d20;
            fmov x26, d22;
            b =>labels.finish
        );
    }

    fn x87_add_normalize(&mut self, ready: DynamicLabel) {
        let high = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            cbnz x17, =>high;
            mov x17, x16;
            mov x16, xzr;
            fmov x25, d17;
            sub x25, x25, 64;
            fmov d17, x25;
            =>high;
            clz x25, x17;
            cbz x25, =>ready;
            mov x26, 64;
            sub x26, x26, x25;
            lsr x23, x16, x26;
            lsl x17, x17, x25;
            orr x17, x17, x23;
            lsl x16, x16, x25;
            fmov x18, d17;
            sub x18, x18, x25;
            fmov d17, x18;
            b =>ready
        );
    }

    fn x87_add_carry(&mut self, ready: DynamicLabel, carry: DynamicLabel) {
        self.code.dynamic_label(carry);
        self.constant(23, 1 << 63);
        dynasm!(self.code; .arch aarch64;
            mov x26, x17;
            mov x25, x16;
            lsr x17, x26, 1;
            orr x17, x17, x23;
            lsr x16, x25, 1;
            lsl x18, x26, 63;
            orr x16, x16, x18;
            and x18, x25, 1;
            orr x16, x16, x18;
            fmov x25, d17;
            add x25, x25, 1;
            fmov d17, x25;
            b =>ready
        );
    }

    fn x87_add_cancelled(&mut self, commit: DynamicLabel, cancelled: DynamicLabel) {
        self.code.dynamic_label(cancelled);
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x26, x23, 10, 2;
            cmp x26, 1;
            cset x26, eq;
            fmov x24, d20
        );
        self.x87_arithmetic_zero(commit);
    }
}
