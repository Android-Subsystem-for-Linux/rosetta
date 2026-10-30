//! 80 位到 32/64 位浮点的独立舍入、特殊值与内存提交。
use super::*;

impl Compiler {
    pub(super) fn x87_store_narrow(
        &mut self,
        instruction: &Instruction,
        width: X87Width,
        pop: bool,
    ) -> Result<(), CompileError> {
        let bytes = if width == X87Width::Single { 4 } else { 8 };
        dynasm!(self.code; .arch aarch64; fmov d17, x17; fmov x16, d16);
        self.x64_write_probe(instruction, bytes, false);
        dynasm!(self.code; .arch aarch64; fmov x16, d16; fmov x17, d17; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        if width == X87Width::Single {
            dynasm!(self.code; .arch aarch64; str w17, [x16]);
        } else {
            dynasm!(self.code; .arch aarch64; str x17, [x16]);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
        if pop {
            self.x87_pop(instruction);
        } else {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    pub(super) fn x87_narrow_value(&mut self, width: X87Width) {
        let single = width == X87Width::Single;
        let (precision, minimum, maximum, bias): (u32, i64, i64, i64) = if single {
            (24_u32, -126_i64, 127_i64, 127_i64)
        } else {
            (53_u32, -1022_i64, 1023_i64, 1023_i64)
        };
        let zero = self.code.new_dynamic_label();
        let nonzero = self.code.new_dynamic_label();
        let special = self.code.new_dynamic_label();
        let subnormal = self.code.new_dynamic_label();
        let overflow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            lsr x26, x18, 15;
            and x23, x18, 0x7fff;
            cbnz x23, =>nonzero;
            cbz x17, =>zero;
            mov x23, 1;
            =>nonzero
        );
        dynasm!(self.code; .arch aarch64; mov x16, x17);
        self.constant(25, 0x7fff);
        dynasm!(self.code; .arch aarch64;
            cmp x23, x25;
            b.eq =>special;
            mov x18, x23
        );
        self.constant(25, 16383);
        dynasm!(self.code; .arch aarch64; sub x18, x18, x25);
        self.constant(25, maximum as u64);
        dynasm!(self.code; .arch aarch64; cmp x18, x25; b.gt =>overflow);
        self.constant(25, minimum as u64);
        dynasm!(self.code; .arch aarch64; cmp x18, x25; b.lt =>subnormal);
        self.x87_narrow_normal(single, precision, bias, overflow, done);
        self.code.dynamic_label(subnormal);
        self.x87_narrow_subnormal(single, precision, minimum, done);
        self.code.dynamic_label(overflow);
        self.x87_narrow_overflow(single, precision, maximum, bias, done);
        self.code.dynamic_label(special);
        self.x87_narrow_special(single, precision, done);
        self.code.dynamic_label(zero);
        self.x87_narrow_raw_sign(single);
        dynasm!(self.code; .arch aarch64; b =>done);
        self.code.dynamic_label(done);
    }

    fn x87_narrow_normal(
        &mut self,
        single: bool,
        precision: u32,
        bias: i64,
        overflow: DynamicLabel,
        done: DynamicLabel,
    ) {
        let maximum = if single { 127 } else { 1023 };
        let normalized = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            mov x25, u64::from(64 - precision);
            lsr x17, x17, x25;
            mov x23, 1;
            lsl x23, x23, x25;
            sub x23, x23, 1;
            and x16, x16, x23
        );
        self.x87_round_component();
        self.constant(23, 1_u64 << precision);
        dynasm!(self.code; .arch aarch64; cmp x17, x23; b.ne =>normalized; lsr x17, x17, 1; add x18, x18, 1; =>normalized);
        self.constant(23, maximum);
        dynasm!(self.code; .arch aarch64; cmp x18, x23; b.gt =>overflow);
        self.x87_narrow_pending_pe();
        self.constant(23, bias as u64);
        dynasm!(self.code; .arch aarch64;
            add x18, x18, x23;
            lsl x18, x18, precision - 1
        );
        self.constant(23, (1_u64 << (precision - 1)) - 1);
        dynasm!(self.code; .arch aarch64; and x17, x17, x23; orr x17, x17, x18);
        self.x87_narrow_or_sign(single);
        dynasm!(self.code; .arch aarch64; b =>done);
    }

    fn x87_narrow_subnormal(
        &mut self,
        single: bool,
        precision: u32,
        minimum: i64,
        done: DynamicLabel,
    ) {
        let zero = self.code.new_dynamic_label();
        let rounded = self.code.new_dynamic_label();
        let minimum_normal = self.code.new_dynamic_label();
        self.constant(25, (64 + minimum - i64::from(precision)) as u64);
        dynasm!(self.code; .arch aarch64;
            sub x25, x25, x18;
            cmp x25, 64;
            b.hs =>zero;
            lsr x17, x17, x25;
            mov x23, 1;
            lsl x23, x23, x25;
            sub x23, x23, 1;
            and x16, x16, x23;
            b =>rounded;
            =>zero;
            mov x17, xzr;
            =>rounded
        );
        self.x87_round_component();
        self.x87_narrow_pending_pe();
        self.constant(23, 1_u64 << (precision - 1));
        dynasm!(self.code; .arch aarch64; cmp x17, x23; b.eq =>minimum_normal);
        self.x87_narrow_pending_ue();
        self.x87_narrow_or_sign(single);
        dynasm!(self.code; .arch aarch64; b =>done; =>minimum_normal);
        self.constant(23, 1_u64 << (precision - 1));
        dynasm!(self.code; .arch aarch64; mov x17, x23);
        self.x87_narrow_or_sign(single);
        dynasm!(self.code; .arch aarch64; b =>done);
    }

    fn x87_round_component(&mut self) {
        let nearest = self.code.new_dynamic_label();
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        let increment = self.code.new_dynamic_label();
        let halfway = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x23, x23, 10, 2;
            cbz x23, =>nearest;
            cmp x23, 1;
            b.eq =>down;
            cmp x23, 2;
            b.eq =>up;
            b =>done;
            =>nearest;
            cmp x25, 64;
            b.hi =>done;
            b.eq =>halfway;
            mov x23, 1;
            lsl x23, x23, x25;
            lsr x23, x23, 1;
            cmp x16, x23;
            b.hi =>increment;
            b.ne =>done;
            tst x17, 1;
            b.eq =>done;
            b =>increment;
            =>halfway
        );
        self.constant(23, 1 << 63);
        dynasm!(self.code; .arch aarch64;
            cmp x16, x23;
            b.hi =>increment;
            b.ne =>done;
            tst x17, 1;
            b.eq =>done;
            b =>increment;
            =>down;
            cmp x26, 0;
            b.eq =>done;
            cmp x16, 0;
            b.eq =>done;
            b =>increment;
            =>up;
            cmp x26, 0;
            b.ne =>done;
            cmp x16, 0;
            b.eq =>done;
            =>increment;
            add x17, x17, 1;
            =>done
        );
    }

    fn x87_narrow_special(&mut self, single: bool, precision: u32, done: DynamicLabel) {
        let infinity = self.code.new_dynamic_label();
        let nonzero = self.code.new_dynamic_label();
        let quiet = self.code.new_dynamic_label();
        self.constant(23, 1 << 63);
        dynasm!(self.code; .arch aarch64; cmp x17, x23; b.eq =>infinity);
        dynasm!(self.code; .arch aarch64; mov x25, u64::from(64 - precision); lsr x17, x17, x25);
        self.constant(23, (1_u64 << (precision - 1)) - 1);
        dynasm!(self.code; .arch aarch64; and x17, x17, x23; cbnz x17, =>nonzero; mov x17, 1; =>nonzero);
        self.constant(23, 1 << 62);
        dynasm!(self.code; .arch aarch64; and x25, x16, x23; cbnz x25, =>quiet);
        dynasm!(self.code; .arch aarch64; orr x24, x24, 1);
        self.constant(23, 1_u64 << (precision - 2));
        dynasm!(self.code; .arch aarch64; orr x17, x17, x23; =>quiet);
        self.constant(
            23,
            if single {
                0x7f80_0000
            } else {
                0x7ff0_0000_0000_0000
            },
        );
        dynasm!(self.code; .arch aarch64; orr x17, x17, x23);
        self.x87_narrow_or_sign(single);
        dynasm!(self.code; .arch aarch64; b =>done; =>infinity);
        self.constant(
            23,
            if single {
                0x7f80_0000
            } else {
                0x7ff0_0000_0000_0000
            },
        );
        dynasm!(self.code; .arch aarch64; mov x17, x23);
        self.x87_narrow_or_sign(single);
        dynasm!(self.code; .arch aarch64; b =>done);
    }

    fn x87_narrow_overflow(
        &mut self,
        single: bool,
        precision: u32,
        maximum: i64,
        bias: i64,
        done: DynamicLabel,
    ) {
        let infinity = self.code.new_dynamic_label();
        let maximum_finite = self.code.new_dynamic_label();
        let check_up = self.code.new_dynamic_label();
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x23, x23, 10, 2;
            cbz x23, =>infinity;
            cmp x23, 1;
            b.ne =>check_up;
            cbnz x26, =>infinity;
            =>check_up;
            cmp x23, 2;
            b.ne =>maximum_finite;
            cbz x26, =>infinity;
            =>maximum_finite
        );
        self.constant(23, ((maximum + bias) as u64) << (precision - 1));
        self.constant(25, (1_u64 << (precision - 1)) - 1);
        dynasm!(self.code; .arch aarch64; orr x23, x23, x25; mov x17, x23);
        self.x87_narrow_or_sign(single);
        self.constant(25, 0x28);
        dynasm!(self.code; .arch aarch64; orr x24, x24, x25; b =>done; =>infinity);
        self.constant(23, ((maximum + bias + 1) as u64) << (precision - 1));
        dynasm!(self.code; .arch aarch64; mov x17, x23);
        self.x87_narrow_or_sign(single);
        self.constant(25, 0x28);
        dynasm!(self.code; .arch aarch64; orr x24, x24, x25; b =>done);
    }

    fn x87_narrow_pending_pe(&mut self) {
        dynasm!(self.code; .arch aarch64;
            cmp x16, 0;
            cset x25, ne;
            lsl x25, x25, 5;
            orr x24, x24, x25
        );
    }

    fn x87_narrow_pending_ue(&mut self) {
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; cbz x16, =>done; orr x24, x24, 0x10; =>done);
    }

    fn x87_narrow_raw_sign(&mut self, single: bool) {
        dynasm!(self.code; .arch aarch64; lsl x17, x26, if single { 31 } else { 63 });
    }

    fn x87_narrow_or_sign(&mut self, single: bool) {
        dynasm!(self.code; .arch aarch64; lsl x23, x26, if single { 31 } else { 63 }; orr x17, x17, x23);
    }
}
