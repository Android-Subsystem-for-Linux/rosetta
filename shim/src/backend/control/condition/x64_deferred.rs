//! 从 x19–x22 的操作数、结果与类型按需求条件；不改写记录或完整物化 RFLAGS。
use super::*;
use crate::state::Frame;
use dynasmrt::DynasmApi;

impl Compiler {
    pub(super) fn x64_deferred_condition(&mut self, condition: u8, taken: DynamicLabel) {
        let ordinary = self.code.new_dynamic_label();
        let materialized = self.code.new_dynamic_label();
        let cold = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.deferred_conditions.push(DeferredCondition {
            entry: cold,
            condition,
            continuation: materialized,
            pc: self.active_pc,
            layout: self.active_layout,
        });
        dynasm!(self.code; .arch aarch64; and w16, w22, 0xfff);
        self.zero_condition(16, false, true, ordinary);
        self.load64(16, Frame::FLAGS);
        dynasm!(self.code; .arch aarch64; b =>materialized; =>ordinary);
        dynasm!(self.code; .arch aarch64; and w16, w22, 0xe00);
        self.zero_condition(16, false, true, cold);
        self.x64_deferred_regular(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>materialized);
        self.x64_deferred_materialized_condition(condition, taken);
        self.code.dynamic_label(done);
    }

    pub(in crate::backend) fn finish_x64_conditions(&mut self) {
        for path in std::mem::take(&mut self.deferred_conditions) {
            // 每个使用点独有的来源和布局必须随冷代码移动，不能继承末条指令的恢复状态。
            self.checkpoint_raw(path.pc, path.layout, false);
            self.code.dynamic_label(path.entry);
            let carry = self.code.new_dynamic_label();
            let double_shift = self.code.new_dynamic_label();
            let evaluate = self.code.new_dynamic_label();
            let flags = Self::x64_condition_flags(path.condition);
            self.x64_bit_condition(22, 11, true, double_shift);
            self.x64_bit_condition(22, 10, true, carry);
            self.x64_rotate_deferred_flags(flags);
            dynasm!(self.code; .arch aarch64; b =>evaluate; =>carry);
            self.x64_carry_deferred_flags(flags);
            dynasm!(self.code; .arch aarch64; b =>evaluate; =>double_shift);
            self.x64_double_shift_deferred_flags(flags);
            self.code.dynamic_label(evaluate);
            dynasm!(self.code; .arch aarch64; b =>(path.continuation));
        }
    }

    #[expect(
        clippy::absurd_extreme_comparisons,
        clippy::eq_op,
        reason = "dynasm 的动态位域位置与常数 width=1 会展开恒定的范围检查和 1-1"
    )]
    fn x64_deferred_materialized_condition(&mut self, condition: u8, taken: DynamicLabel) {
        let flags = Self::x64_condition_flags(condition);
        for (flag, present, value, destination) in [(CF, 12, 13, 0), (ZF, 14, 15, 6)] {
            if flags & flag == 0 {
                continue;
            }
            let skip = self.code.new_dynamic_label();
            self.x64_bit_condition(22, present, false, skip);
            dynasm!(self.code; .arch aarch64; ubfx x17, x22, value, 1; bfi x16, x17, destination, 1; =>skip);
        }
        self.x64_materialized_condition(condition, taken);
    }

    fn x64_condition_flags(condition: u8) -> u64 {
        [OF, CF, ZF, CF | ZF, SF, PF, SF | OF, ZF | SF | OF][usize::from(condition / 2)]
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
        self.x64_bit_condition(22, 14, false, ordinary);
        self.x64_bit_condition(22, 15, !nonzero, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>ordinary);
        self.x64_bit_condition(22, 8, true, bitcount);
        self.x64_deferred_width(|compiler, width| match width {
            Width::Byte | Width::Half => {
                dynasm!(compiler.code; .arch aarch64; and w16, w21, width.mask() as u32);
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
        self.x64_bit_condition(22, 8, true, bitcount);
        self.x64_result_sign(register, nonzero, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>bitcount);
        self.x64_bitcount_sign(register, nonzero, taken);
        self.code.dynamic_label(done);
    }

    fn x64_result_sign(&mut self, register: u8, nonzero: bool, taken: DynamicLabel) {
        self.x64_deferred_width(|compiler, width| {
            compiler.x64_bit_condition(register, width.bits() - 1, nonzero, taken);
        });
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
        self.x64_result_sign(17, condition & 1 == 0, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>logical);
        if condition >= 12 {
            self.x64_result_sign(21, condition & 1 == 0, taken);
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
        self.x64_bit_condition(22, 8, true, bitcount);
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
        self.x64_bit_condition(22, 12, false, ordinary);
        self.x64_bit_condition(22, 13, condition == 2, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>ordinary);
        self.x64_bit_condition(22, 8, true, bitcount);
        dynasm!(self.code; .arch aarch64;
            and w16, w22, 7;
            cmp w16, 7;
            b.eq =>multiply;
            cmp w16, 6;
            b.eq =>shift
        );
        self.x64_bit_condition(22, 5, true, preserve);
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
        let right = self.code.new_dynamic_label();
        let formed = self.code.new_dynamic_label();
        self.x64_deferred_shift_count();
        dynasm!(self.code; .arch aarch64; cmp x17, 1; mov x17, xzr; b.ne =>formed);
        self.x64_bit_condition(22, 6, true, formed);
        self.x64_bit_condition(22, 5, true, right);
        dynasm!(self.code; .arch aarch64; eor x17, x19, x21; b =>formed; =>right; mov x17, x19; =>formed);
        if condition >= 12 {
            dynasm!(self.code; .arch aarch64; eor x17, x17, x21);
        }
        self.x64_result_sign(17, condition & 1 == 0, taken);
    }

    fn x64_shift_carry(&mut self, condition: u8, taken: DynamicLabel) {
        let right = self.code.new_dynamic_label();
        let overflow = self.code.new_dynamic_label();
        let sign = self.code.new_dynamic_label();
        let shifted = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_deferred_shift_count();
        dynasm!(self.code; .arch aarch64; cmp x17, x16; b.hi =>overflow);
        self.x64_bit_condition(22, 5, true, right);
        self.x64_bit_condition(22, 6, true, right);
        dynasm!(self.code; .arch aarch64; sub x17, x16, x17; b =>shifted; =>right;
            sub x17, x17, 1; =>shifted; lsrv x16, x19, x17; and x16, x16, 1; b =>done;
            =>overflow);
        self.x64_bit_condition(22, 6, true, sign);
        dynasm!(self.code; .arch aarch64; mov x16, xzr; b =>done; =>sign;
            sub x17, x16, 1; lsrv x16, x19, x17; and x16, x16, 1; =>done);
        self.x64_bit_condition(16, 0, condition == 2, taken);
    }

    /// x16 是位宽，x17 是按该位宽屏蔽后的计数。
    fn x64_deferred_shift_count(&mut self) {
        let ready = self.code.new_dynamic_label();
        self.x64_record_bits();
        dynasm!(self.code; .arch aarch64; mov x16, x17; and x17, x20, 0x1f;
            cmp x16, 64; b.ne =>ready; and x17, x20, 0x3f; =>ready);
    }

    fn x64_multiply_condition(&mut self, condition: u8, taken: DynamicLabel) {
        let unsigned = self.code.new_dynamic_label();
        let compared = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 5, false, unsigned);
        self.x64_record_bits();
        dynasm!(self.code; .arch aarch64; neg x17, x17; lslv x17, x21, x17;
            asr x17, x17, 63; eor x16, x19, x17; cmp x16, 0; b =>compared;
            =>unsigned; cmp x19, 0; =>compared);
        if condition >= 12 {
            dynasm!(self.code; .arch aarch64; cset x16, ne);
            self.x64_deferred_width(|compiler, width| {
                dynasm!(compiler.code; .arch aarch64; lsr x17, x21, u32::from(width.bits() - 1);
                    eor x16, x16, x17; and x16, x16, 1);
                compiler.x64_bit_condition(16, 0, condition & 1 == 0, taken);
            });
        } else {
            self.native_condition(if condition & 1 == 0 { 1 } else { 0 }, taken);
        }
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
        dynasm!(self.code; .arch aarch64; cmp w16, 0x60; b.lo =>result);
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
        self.x64_result_sign(register, nonzero, taken);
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

    fn x64_deferred_compare(&mut self, left: u8, right: u8, condition: u8, taken: DynamicLabel) {
        self.x64_record_compare(left, right);
        self.native_condition(if condition == 2 { 3 } else { 2 }, taken);
    }

    pub(super) fn x64_deferred_width(&mut self, mut emit: impl FnMut(&mut Self, Width)) {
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
