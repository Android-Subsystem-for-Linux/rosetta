//! x87 精度控制、128 位舍入、渐进下溢与溢出结果。
use super::*;

impl Compiler {
    pub(in crate::backend::control::x64::x87) fn x87_arithmetic_round(
        &mut self,
        labels: &ArithmeticLabels,
    ) {
        let overflow = self.code.new_dynamic_label();
        let denormal = self.code.new_dynamic_label();
        let dispatch = self.code.new_dynamic_label();
        self.code.dynamic_label(labels.finish);
        dynasm!(self.code; .arch aarch64;
            fmov d19, xzr;
            fmov d21, xzr;
            fmov d17, x18;
            fmov d18, x26
        );
        self.constant(25, 16383);
        dynasm!(self.code; .arch aarch64; cmp x18, x25; b.gt =>overflow);
        self.constant(25, (-16382_i64) as u64);
        dynasm!(self.code; .arch aarch64;
            cmp x18, x25;
            b.lt =>denormal;
            b =>dispatch;
            =>denormal;
            sub x25, x25, x18;
            mov x26, 1;
            fmov d21, x26
        );
        self.x87_arithmetic_shift_right();
        dynasm!(self.code; .arch aarch64; b =>dispatch);
        self.code.dynamic_label(overflow);
        self.x87_arithmetic_overflow(labels.commit);
        self.code.dynamic_label(dispatch);
        self.x87_arithmetic_precision(labels.commit);
    }

    fn x87_arithmetic_shift_right(&mut self) {
        let whole = self.code.new_dynamic_label();
        let beyond = self.code.new_dynamic_label();
        let discarded = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            cmp x25, 64;
            b.eq =>whole;
            b.hi =>beyond;
            mov x18, x17;
            mov x23, x16;
            lsr x17, x18, x25;
            lsr x16, x23, x25;
            mov x26, 64;
            sub x26, x26, x25;
            lsl x18, x18, x26;
            orr x16, x16, x18;
            mov x26, 1;
            lsl x26, x26, x25;
            sub x26, x26, 1;
            and x23, x23, x26;
            cmp x23, 0;
            cset x23, ne;
            orr x16, x16, x23;
            b =>done;
            =>whole;
            mov x23, x16;
            mov x16, x17;
            mov x17, xzr;
            cmp x23, 0;
            cset x23, ne;
            orr x16, x16, x23;
            b =>done;
            =>beyond;
            cmp x25, 128;
            b.hs =>discarded;
            sub x25, x25, 64;
            mov x18, x17;
            mov x23, x16;
            lsr x16, x18, x25;
            mov x17, xzr;
            mov x26, 1;
            lsl x26, x26, x25;
            sub x26, x26, 1;
            and x18, x18, x26;
            orr x18, x18, x23;
            cmp x18, 0;
            cset x18, ne;
            orr x16, x16, x18;
            b =>done;
            =>discarded;
            mov x17, xzr;
            mov x16, 1;
            =>done
        );
    }

    fn x87_arithmetic_precision(&mut self, commit: DynamicLabel) {
        let single = self.code.new_dynamic_label();
        let double = self.code.new_dynamic_label();
        let have_precision = self.code.new_dynamic_label();
        let wide = self.code.new_dynamic_label();
        let round = self.code.new_dynamic_label();
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x23, x23, 8, 2;
            cbz x23, =>single;
            cmp x23, 2;
            b.eq =>double;
            mov x23, 64;
            mov x25, xzr;
            b =>have_precision;
            =>single;
            mov x23, 24;
            mov x25, 40;
            b =>have_precision;
            =>double;
            mov x23, 53;
            mov x25, 11;
            =>have_precision;
            fmov d22, x23;
            fmov d23, x25;
            cbz x25, =>wide
        );
        self.x87_arithmetic_narrow_round_bits(round);
        self.code.dynamic_label(wide);
        self.constant(25, 0x7fff_ffff_ffff_ffff);
        dynasm!(self.code; .arch aarch64;
            lsr x23, x16, 63;
            and x25, x16, x25;
            cmp x25, 0;
            cset x26, ne;
            orr x25, x23, x26;
            =>round;
            fmov d16, x25;
            cmp x25, 0;
            cset x18, ne;
            lsl x18, x18, 5;
            orr x24, x24, x18
        );
        self.x87_arithmetic_round_direction();
        self.x87_arithmetic_pack(commit);
    }

    fn x87_arithmetic_narrow_round_bits(&mut self, round: DynamicLabel) {
        dynasm!(self.code; .arch aarch64;
            mov x18, x17;
            lsr x17, x17, x25;
            sub x25, x25, 1;
            lsr x23, x18, x25;
            and x23, x23, 1;
            mov x26, 1;
            lsl x26, x26, x25;
            sub x26, x26, 1;
            and x26, x18, x26;
            orr x26, x26, x16;
            cmp x26, 0;
            cset x26, ne;
            orr x25, x23, x26;
            b =>round
        );
    }

    fn x87_arithmetic_round_direction(&mut self) {
        let nearest = self.code.new_dynamic_label();
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        let increment = self.code.new_dynamic_label();
        let rounded = self.code.new_dynamic_label();
        self.load64(16, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x16, x16, 10, 2;
            fmov x18, d18;
            cbz x16, =>nearest;
            cmp x16, 1;
            b.eq =>down;
            cmp x16, 2;
            b.eq =>up;
            b =>rounded;
            =>nearest;
            cbz x23, =>rounded;
            cbnz x26, =>increment;
            tst x17, 1;
            b.eq =>rounded;
            b =>increment;
            =>down;
            cbz x18, =>rounded;
            cbz x25, =>rounded;
            b =>increment;
            =>up;
            cbnz x18, =>rounded;
            cbz x25, =>rounded;
            =>increment;
            add x17, x17, 1;
            mov x16, 1;
            fmov d19, x16;
            =>rounded
        );
    }

    fn x87_arithmetic_pack(&mut self, commit: DynamicLabel) {
        let subnormal = self.code.new_dynamic_label();
        let wide = self.code.new_dynamic_label();
        let bump = self.code.new_dynamic_label();
        let exponent = self.code.new_dynamic_label();
        let overflow = self.code.new_dynamic_label();
        let minimum_normal = self.code.new_dynamic_label();
        let sign = self.code.new_dynamic_label();
        let no_ue = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            fmov x25, d21;
            cbnz x25, =>subnormal;
            fmov x23, d22;
            cmp x23, 64;
            b.eq =>wide;
            mov x25, 1;
            lsl x25, x25, x23;
            cmp x17, x25;
            b.ne =>exponent;
            lsr x17, x17, 1;
            b =>bump;
            =>wide;
            cbnz x17, =>exponent;
            mov x17, 1;
            lsl x17, x17, 63;
            =>bump;
            fmov x18, d17;
            add x18, x18, 1;
            fmov d17, x18;
            =>exponent;
            fmov x18, d17
        );
        self.constant(25, 16383);
        dynasm!(self.code; .arch aarch64;
            cmp x18, x25;
            b.gt =>overflow;
            add x18, x18, x25;
            fmov x25, d23;
            lsl x17, x17, x25;
            b =>sign;
            =>subnormal;
            fmov x25, d23;
            lsl x17, x17, x25;
            tbnz x17, 63, =>minimum_normal;
            fmov x25, d16;
            cbz x25, =>no_ue;
            orr x24, x24, 0x10;
            =>no_ue;
            mov x18, xzr;
            b =>sign;
            =>minimum_normal;
            mov x18, 1;
            =>sign;
            fmov x26, d18;
            lsl x25, x26, 15;
            orr x18, x18, x25;
            b =>commit;
            =>overflow
        );
        self.x87_arithmetic_overflow(commit);
    }

    fn x87_arithmetic_overflow(&mut self, commit: DynamicLabel) {
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        let infinity = self.code.new_dynamic_label();
        let maximum = self.code.new_dynamic_label();
        let single = self.code.new_dynamic_label();
        let double = self.code.new_dynamic_label();
        let result = self.code.new_dynamic_label();
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            mov x26, 0x28;
            orr x24, x24, x26;
            ubfx x25, x23, 10, 2;
            cbz x25, =>infinity;
            cmp x25, 1;
            b.eq =>down;
            cmp x25, 2;
            b.eq =>up;
            b =>maximum;
            =>down;
            fmov x26, d18;
            cbnz x26, =>infinity;
            b =>maximum;
            =>up;
            fmov x26, d18;
            cbz x26, =>infinity;
            b =>maximum;
            =>infinity;
            mov x17, 1;
            lsl x17, x17, 63;
            mov x18, 1;
            lsl x18, x18, 15;
            sub x18, x18, 1;
            mov x25, xzr;
            b =>result;
            =>maximum;
            mvn x17, xzr;
            mov x18, 1;
            lsl x18, x18, 15;
            sub x18, x18, 2;
            ubfx x25, x23, 8, 2;
            cbz x25, =>single;
            cmp x25, 2;
            b.eq =>double;
            mov x25, xzr;
            b =>result;
            =>single;
            mov x25, 40;
            b =>result;
            =>double;
            mov x25, 11;
            =>result;
            lsl x17, x17, x25;
            fmov x26, d18;
            lsl x25, x26, 15;
            orr x18, x18, x25;
            b =>commit
        );
    }
}
