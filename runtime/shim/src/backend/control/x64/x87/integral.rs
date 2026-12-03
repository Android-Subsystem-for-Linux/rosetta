//! FRNDINT 直接在 80 位 ST0 上完成整数舍入。
use super::*;

impl Compiler {
    pub(super) fn x87_round_integral(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        let no_nan = self.code.new_dynamic_label();
        let finite = self.code.new_dynamic_label();
        let commit = self.code.new_dynamic_label();
        self.x87_read_stack(0);
        dynasm!(self.code; .arch aarch64; fmov d16, x17; fmov d17, x18);
        self.x87_arithmetic_class();
        self.x87_arithmetic_unary_nan(commit, no_nan);
        self.code.dynamic_label(no_nan);
        dynasm!(self.code; .arch aarch64;
            cmp x25, 0;
            b.eq =>finite;
            fmov x17, d16;
            fmov x18, d17;
            fmov d19, xzr;
            b =>commit;
            =>finite;
            fmov x17, d16;
            fmov x18, d17
        );
        self.x87_arithmetic_normalize();
        self.x87_integral_finite(commit);
        self.code.dynamic_label(commit);
        self.x87_tag_from_value();
        self.x87_apply_exceptions(instruction);
        self.x87_arithmetic_condition();
        self.x87_write_stack(instruction, 0, false);
        Ok(())
    }

    fn x87_integral_finite(&mut self, commit: DynamicLabel) {
        let already = self.code.new_dynamic_label();
        let fraction = self.code.new_dynamic_label();
        let rounded = self.code.new_dynamic_label();
        let pack = self.code.new_dynamic_label();
        let zero = self.code.new_dynamic_label();
        let one = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            fmov d19, xzr;
            cmp x18, 63;
            b.ge =>already;
            cmp x18, 0;
            b.lt =>fraction;
            mov x25, 63;
            sub x25, x25, x18;
            mov x16, x17;
            lsr x17, x17, x25;
            mov x23, 1;
            lsl x23, x23, x25;
            sub x23, x23, 1;
            and x16, x16, x23;
            cmp x16, 0;
            cset x23, ne;
            lsl x23, x23, 5;
            orr x24, x24, x23
        );
        self.x87_integral_round(rounded);
        self.code.dynamic_label(rounded);
        dynasm!(self.code; .arch aarch64;
            cbz x17, =>zero;
            clz x25, x17;
            lsl x17, x17, x25
        );
        self.constant(18, 16446);
        dynasm!(self.code; .arch aarch64; sub x18, x18, x25; b =>pack);
        self.code.dynamic_label(already);
        self.constant(25, 16383);
        dynasm!(self.code; .arch aarch64; add x18, x18, x25; b =>pack);
        self.code.dynamic_label(fraction);
        self.x87_integral_fraction(zero, one);
        self.code.dynamic_label(one);
        self.constant(17, 1 << 63);
        self.constant(18, 16383);
        dynasm!(self.code; .arch aarch64; mov x25, 1; fmov d19, x25);
        self.code.dynamic_label(pack);
        dynasm!(self.code; .arch aarch64;
            lsl x25, x26, 15;
            orr x18, x18, x25;
            b =>commit;
            =>zero;
            mov x17, xzr;
            lsl x18, x26, 15;
            b =>commit
        );
    }

    fn x87_integral_round(&mut self, rounded: DynamicLabel) {
        let nearest = self.code.new_dynamic_label();
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        let increment = self.code.new_dynamic_label();
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x23, x23, 10, 2;
            cbz x23, =>nearest;
            cmp x23, 1;
            b.eq =>down;
            cmp x23, 2;
            b.eq =>up;
            b =>rounded;
            =>nearest;
            mov x23, 1;
            lsl x23, x23, x25;
            lsr x23, x23, 1;
            cmp x16, x23;
            b.hi =>increment;
            b.lo =>rounded;
            tst x17, 1;
            b.eq =>rounded;
            b =>increment;
            =>down;
            cbz x26, =>rounded;
            cbz x16, =>rounded;
            b =>increment;
            =>up;
            cbnz x26, =>rounded;
            cbz x16, =>rounded;
            =>increment;
            add x17, x17, 1;
            mov x23, 1;
            fmov d19, x23;
            b =>rounded
        );
    }

    fn x87_integral_fraction(&mut self, zero: DynamicLabel, one: DynamicLabel) {
        let nearest = self.code.new_dynamic_label();
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            orr x24, x24, 0x20;
            ubfx x23, x23, 10, 2;
            cbz x23, =>nearest;
            cmp x23, 1;
            b.eq =>down;
            cmp x23, 2;
            b.eq =>up;
            b =>zero;
            =>nearest;
            cmn x18, 1;
            b.ne =>zero;
            mov x23, 1;
            lsl x23, x23, 63;
            cmp x17, x23;
            b.eq =>zero;
            b =>one;
            =>down;
            cbnz x26, =>one;
            b =>zero;
            =>up;
            cbz x26, =>one;
            b =>zero
        );
    }
}
