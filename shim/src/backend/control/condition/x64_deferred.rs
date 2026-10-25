//! 从 x19–x22 的操作数、结果与类型按需求条件；不改写记录或完整物化 RFLAGS。
use super::*;
use crate::state::Frame;
use dynasmrt::DynasmApi;

impl Compiler {
    pub(super) fn x64_deferred_condition(&mut self, condition: u8, taken: DynamicLabel) {
        let ordinary = self.code.new_dynamic_label();
        let rotate = self.code.new_dynamic_label();
        let carry = self.code.new_dynamic_label();
        let double_shift = self.code.new_dynamic_label();
        let materialized = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0xf000);
        self.zero_condition(16, false, false, ordinary);
        dynasm!(self.code; .arch aarch64; and w16, w22, 0xfff);
        self.zero_condition(16, false, true, ordinary);
        self.load64(16, Frame::FLAGS);
        dynasm!(self.code; .arch aarch64; b =>materialized; =>ordinary;
            and w16, w22, 0x800);
        self.zero_condition(16, false, true, double_shift);
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x400);
        self.zero_condition(16, false, true, carry);
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x200);
        self.zero_condition(16, false, true, rotate);
        self.x64_deferred_regular(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>rotate);
        self.x64_rotate_deferred_flags();
        dynasm!(self.code; .arch aarch64; b =>materialized; =>carry);
        self.x64_carry_deferred_flags();
        dynasm!(self.code; .arch aarch64; b =>materialized; =>double_shift);
        self.x64_double_shift_deferred_flags();
        self.code.dynamic_label(materialized);
        self.x64_deferred_materialized_condition(condition, taken);
        self.code.dynamic_label(done);
    }

    fn x64_deferred_materialized_condition(&mut self, condition: u8, taken: DynamicLabel) {
        let zero = self.code.new_dynamic_label();
        let evaluate = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w17, w22, 0x1000);
        self.zero_condition(17, false, false, zero);
        dynasm!(self.code; .arch aarch64;
            lsr x17, x22, 13;
            and x17, x17, 1;
            bfi x16, x17, 0, 1;
            =>zero;
            and w17, w22, 0x4000
        );
        self.zero_condition(17, false, false, evaluate);
        dynasm!(self.code; .arch aarch64;
            lsr x17, x22, 15;
            and x17, x17, 1;
            bfi x16, x17, 6, 1;
            =>evaluate
        );
        self.x64_materialized_condition(condition, taken);
    }

    fn x64_deferred_regular(&mut self, condition: u8, taken: DynamicLabel) {
        match condition {
            0 | 1 | 12 | 13 => self.x64_deferred_overflow(condition, taken),
            2 | 3 => self.x64_deferred_carry(condition, taken),
            4 | 5 => self.x64_deferred_zero(condition & 1 != 0, taken),
            6 | 14 => {
                self.x64_deferred_zero(false, taken);
                if condition == 6 {
                    self.x64_deferred_carry(2, taken);
                } else {
                    self.x64_deferred_overflow(12, taken);
                }
            }
            7 | 15 => {
                let done = self.code.new_dynamic_label();
                self.x64_deferred_zero(false, done);
                if condition == 7 {
                    self.x64_deferred_carry(3, taken);
                } else {
                    self.x64_deferred_overflow(13, taken);
                }
                self.code.dynamic_label(done);
            }
            8 | 9 => self.x64_deferred_sign(21, condition & 1 == 0, taken),
            10 | 11 => self.x64_parity_condition(condition, taken),
            _ => unreachable!("validated x64 condition"),
        }
    }

    fn x64_deferred_zero(&mut self, nonzero: bool, taken: DynamicLabel) {
        let ordinary = self.code.new_dynamic_label();
        let bitcount = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x4000);
        self.zero_condition(16, false, false, ordinary);
        self.x64_bit_condition(22, 15, !nonzero, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>ordinary; and w16, w22, 0x100);
        self.zero_condition(16, false, true, bitcount);
        self.x64_deferred_width(|compiler, width| match width {
            Width::Byte => {
                dynasm!(compiler.code; .arch aarch64; and w16, w21, 0xff);
                compiler.zero_condition(16, false, nonzero, taken);
            }
            Width::Half => {
                dynasm!(compiler.code; .arch aarch64; and w16, w21, 0xffff);
                compiler.zero_condition(16, false, nonzero, taken);
            }
            _ => compiler.zero_condition(21, width == Width::Double, nonzero, taken),
        });
        dynasm!(self.code; .arch aarch64; b =>done; =>bitcount);
        self.x64_bitcount_zero(nonzero, taken);
        self.code.dynamic_label(done);
    }

    fn x64_deferred_sign(&mut self, register: u8, nonzero: bool, taken: DynamicLabel) {
        let bitcount = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x100);
        self.zero_condition(16, false, true, bitcount);
        self.x64_deferred_width(|compiler, width| {
            compiler.x64_bit_condition(register, width.bits() - 1, nonzero, taken);
        });
        dynasm!(self.code; .arch aarch64; b =>done; =>bitcount);
        self.x64_bitcount_sign(register, nonzero, taken);
        self.code.dynamic_label(done);
    }

    fn x64_arithmetic_overflow(&mut self, condition: u8, taken: DynamicLabel) {
        let logical = self.code.new_dynamic_label();
        let sub = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 7; cmp w16, 2);
        self.native_condition(8, logical);
        dynasm!(self.code; .arch aarch64; eor x16, x19, x20);
        self.x64_bit_condition(22, 0, false, sub);
        dynasm!(self.code; .arch aarch64; mvn x16, x16; =>sub;
            eor x17, x19, x21; and x17, x16, x17);
        if condition >= 12 {
            dynasm!(self.code; .arch aarch64; eor x17, x17, x21);
        }
        // x64_deferred_sign 使用 x16 分派标签；OF 结果必须留在 x17。
        self.x64_deferred_sign(17, condition & 1 == 0, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>logical);
        if condition >= 12 {
            self.x64_deferred_sign(21, condition & 1 == 0, taken);
        } else if condition == 1 {
            dynasm!(self.code; .arch aarch64; b =>taken);
        }
        self.code.dynamic_label(done);
    }

    fn x64_arithmetic_carry(&mut self, condition: u8, taken: DynamicLabel) {
        let logical = self.code.new_dynamic_label();
        let sub = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 7; cmp w16, 2);
        self.native_condition(8, logical);
        self.x64_bit_condition(22, 0, false, sub);
        self.x64_deferred_compare(21, 19, condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>sub);
        self.x64_deferred_compare(19, 20, condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>logical);
        if condition == 3 {
            dynasm!(self.code; .arch aarch64; b =>taken);
        }
        self.code.dynamic_label(done);
    }

    fn x64_deferred_overflow(&mut self, condition: u8, taken: DynamicLabel) {
        let shift = self.code.new_dynamic_label();
        let multiply = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let bitcount = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x100);
        self.zero_condition(16, false, true, bitcount);
        dynasm!(self.code; .arch aarch64;
            and w16, w22, 7;
            cmp w16, 7;
            b.eq =>multiply;
            cmp w16, 6;
            b.eq =>shift
        );
        self.x64_arithmetic_overflow(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>shift);
        self.x64_shift_overflow(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>multiply);
        self.x64_multiply_condition(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>bitcount);
        self.x64_bitcount_condition(condition, taken);
        self.code.dynamic_label(done);
    }

    fn x64_deferred_carry(&mut self, condition: u8, taken: DynamicLabel) {
        let ordinary = self.code.new_dynamic_label();
        let shift = self.code.new_dynamic_label();
        let multiply = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let bitcount = self.code.new_dynamic_label();
        let preserve = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x1000);
        self.zero_condition(16, false, false, ordinary);
        self.x64_bit_condition(22, 13, condition == 2, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>ordinary; and w16, w22, 0x100);
        self.zero_condition(16, false, true, bitcount);
        dynasm!(self.code; .arch aarch64;
            and w16, w22, 7;
            cmp w16, 7;
            b.eq =>multiply;
            cmp w16, 6;
            b.eq =>shift;
            and w16, w22, 0x20
        );
        self.zero_condition(16, false, true, preserve);
        self.x64_arithmetic_carry(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>shift);
        self.x64_shift_carry(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>multiply);
        self.x64_multiply_condition(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>preserve);
        self.x64_bit_condition(22, 6, condition == 2, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>bitcount);
        self.x64_bitcount_condition(condition, taken);
        self.code.dynamic_label(done);
    }

    fn x64_shift_overflow(&mut self, condition: u8, taken: DynamicLabel) {
        self.x64_deferred_width(|compiler, width| {
            let right = compiler.code.new_dynamic_label();
            let zero = compiler.code.new_dynamic_label();
            let evaluate = compiler.code.new_dynamic_label();
            let bits = width.bits();
            dynasm!(compiler.code; .arch aarch64; cmp w20, 1; b.ne =>zero);
            dynasm!(compiler.code; .arch aarch64; and w16, w22, 0x60);
            compiler.zero_condition(16, false, true, right);
            compiler.x64_shift_carry_value(width);
            dynasm!(compiler.code; .arch aarch64;
                lsr x17, x21, u32::from(bits - 1);
                eor x16, x16, x17;
                and x16, x16, 1;
                b =>evaluate;
                =>right
            );
            compiler.x64_bit_condition(22, 6, true, zero);
            dynasm!(compiler.code; .arch aarch64;
                lsr x16, x19, u32::from(bits - 1);
                and x16, x16, 1;
                b =>evaluate;
                =>zero;
                mov w16, wzr;
                =>evaluate
            );
            if condition >= 12 {
                dynasm!(compiler.code; .arch aarch64;
                    lsr x17, x21, u32::from(bits - 1);
                    eor x16, x16, x17;
                    and x16, x16, 1
                );
            }
            compiler.x64_bit_condition(16, 0, condition & 1 == 0, taken);
        });
    }

    fn x64_shift_carry(&mut self, condition: u8, taken: DynamicLabel) {
        self.x64_deferred_width(|compiler, width| {
            compiler.x64_shift_carry_value(width);
            compiler.x64_bit_condition(16, 0, condition == 2, taken);
        });
    }

    fn x64_shift_carry_value(&mut self, width: Width) {
        let right = self.code.new_dynamic_label();
        let overflow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let bits = width.bits();
        dynasm!(self.code; .arch aarch64; mov w16, wzr; and w17, w22, 0x60);
        self.zero_condition(17, false, true, right);
        dynasm!(self.code; .arch aarch64; cmp w20, u32::from(bits); b.hs =>done);
        dynasm!(self.code; .arch aarch64; mov w17, u32::from(bits); sub w17, w17, w20; lsrv x16, x19, x17; and x16, x16, 1);
        dynasm!(self.code; .arch aarch64; b =>done; =>right);
        dynasm!(self.code; .arch aarch64; cmp w20, u32::from(bits); b.hs =>overflow);
        dynasm!(self.code; .arch aarch64; sub w17, w20, 1; lsrv x16, x19, x17; and x16, x16, 1; b =>done; =>overflow);
        self.x64_bit_condition(22, 6, false, done);
        dynasm!(self.code; .arch aarch64; lsr x16, x19, u32::from(bits - 1); and x16, x16, 1);
        self.code.dynamic_label(done);
    }

    #[expect(
        clippy::identity_op,
        reason = "dynasm SBFX with a dynamic width expands the fixed zero lsb"
    )]
    fn x64_multiply_condition(&mut self, condition: u8, taken: DynamicLabel) {
        self.x64_deferred_width(|compiler, width| {
            let unsigned = compiler.code.new_dynamic_label();
            let done = compiler.code.new_dynamic_label();
            let bits = width.bits();
            dynasm!(compiler.code; .arch aarch64; and w16, w22, 0x20);
            compiler.zero_condition(16, false, false, unsigned);
            dynasm!(compiler.code; .arch aarch64;
                sbfx x16, x21, 0, u32::from(bits);
                asr x16, x16, 63;
                eor x16, x19, x16;
                cmp x16, 0;
                cset x16, ne;
                b =>done;
                =>unsigned;
                cmp x19, 0;
                cset x16, ne;
                =>done
            );
            if condition >= 12 {
                dynasm!(compiler.code; .arch aarch64;
                    lsr x17, x21, u32::from(bits - 1);
                    eor x16, x16, x17;
                    and x16, x16, 1
                );
            }
            compiler.x64_bit_condition(16, 0, condition & 1 == 0, taken);
        });
    }

    fn x64_bitcount_condition(&mut self, condition: u8, taken: DynamicLabel) {
        match condition {
            0 | 1 | 12 | 13 => {
                if condition >= 12 {
                    self.x64_bitcount_sign(21, condition == 12, taken);
                } else if condition == 1 {
                    dynasm!(self.code; .arch aarch64; b =>taken);
                }
            }
            2 | 3 => self.x64_bitcount_carry(condition, taken),
            _ => unreachable!("bit count overflow/carry condition"),
        }
    }

    fn x64_bitcount_carry(&mut self, condition: u8, taken: DynamicLabel) {
        let zero = self.code.new_dynamic_label();
        let nonzero = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            and w16, w22, 0xe0;
            cmp w16, 0x20;
            b.eq =>zero;
            cmp w16, 0x40;
            b.eq =>zero;
            cmp w16, 0xc0;
            b.eq =>nonzero;
            cmp w16, 0xe0;
            b.eq =>zero
        );
        if condition == 3 {
            dynasm!(self.code; .arch aarch64; b =>taken);
        }
        dynasm!(self.code; .arch aarch64; b =>done; =>zero);
        self.zero_condition(19, true, condition == 3, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>nonzero);
        self.zero_condition(19, true, condition == 2, taken);
        self.code.dynamic_label(done);
    }

    fn x64_bitcount_zero(&mut self, nonzero: bool, taken: DynamicLabel) {
        let source = self.code.new_dynamic_label();
        let result = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0xe0);
        self.zero_condition(16, false, false, source);
        dynasm!(self.code; .arch aarch64; cmp w16, 0x60; b.ls =>result);
        dynasm!(self.code; .arch aarch64; cmp w16, 0x80; b.ls =>source);
        self.code.dynamic_label(result);
        self.zero_condition(21, true, nonzero, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>source);
        self.zero_condition(19, true, nonzero, taken);
        self.code.dynamic_label(done);
    }

    fn x64_bitcount_sign(&mut self, register: u8, nonzero: bool, taken: DynamicLabel) {
        let result = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0xe0);
        self.zero_condition(16, false, true, result);
        if !nonzero {
            dynasm!(self.code; .arch aarch64; b =>taken);
        }
        dynasm!(self.code; .arch aarch64; b =>done; =>result);
        self.x64_deferred_width(|compiler, width| {
            compiler.x64_bit_condition(register, width.bits() - 1, nonzero, taken);
        });
        self.code.dynamic_label(done);
    }

    pub(super) fn x64_bitcount_parity(&mut self, condition: u8, taken: DynamicLabel) {
        let result = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0xe0);
        self.zero_condition(16, false, true, result);
        if condition == 11 {
            dynasm!(self.code; .arch aarch64; b =>taken);
        }
        dynasm!(self.code; .arch aarch64; b =>done; =>result);
        self.x64_native_parity_condition(condition, taken);
        self.code.dynamic_label(done);
    }

    #[expect(
        clippy::useless_conversion,
        reason = "dynasm dynamic register operands generate conversions"
    )]
    fn x64_deferred_compare(&mut self, left: u8, right: u8, condition: u8, taken: DynamicLabel) {
        self.x64_deferred_width(|compiler, width| {
            match width {
                Width::Double => dynasm!(compiler.code; .arch aarch64; cmp X(left), X(right)),
                Width::Word => dynasm!(compiler.code; .arch aarch64; cmp W(left), W(right)),
                _ => {
                    let mask = (1u32 << width.bits()) - 1;
                    dynasm!(compiler.code; .arch aarch64;
                        and w16, W(left), mask; and w17, W(right), mask; cmp w16, w17);
                }
            }
            compiler.native_condition(if condition == 2 { 3 } else { 2 }, taken);
        });
    }

    fn x64_deferred_width(&mut self, mut emit: impl FnMut(&mut Self, Width)) {
        let narrow = self.code.new_dynamic_label();
        let word = self.code.new_dynamic_label();
        let byte = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 4, false, narrow);
        self.x64_bit_condition(22, 3, false, word);
        emit(self, Width::Double);
        dynasm!(self.code; .arch aarch64; b =>done; =>word);
        emit(self, Width::Word);
        dynasm!(self.code; .arch aarch64; b =>done; =>narrow);
        self.x64_bit_condition(22, 3, false, byte);
        emit(self, Width::Half);
        dynasm!(self.code; .arch aarch64; b =>done; =>byte);
        emit(self, Width::Byte);
        self.code.dynamic_label(done);
    }
}
