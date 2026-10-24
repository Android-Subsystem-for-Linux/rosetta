//! 从 x19–x22 的操作数、结果与类型按需求条件；不改写记录或完整物化 RFLAGS。
use super::*;
use dynasmrt::DynasmApi;

impl Compiler {
    pub(super) fn x64_deferred_condition(&mut self, condition: u8, taken: DynamicLabel) {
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
        let narrow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 3, false, narrow);
        self.zero_condition(21, true, nonzero, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>narrow);
        self.zero_condition(21, false, nonzero, taken);
        self.code.dynamic_label(done);
    }

    fn x64_deferred_sign(&mut self, register: u8, nonzero: bool, taken: DynamicLabel) {
        let narrow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 3, false, narrow);
        self.x64_bit_condition(register, 63, nonzero, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>narrow);
        self.x64_bit_condition(register, 31, nonzero, taken);
        self.code.dynamic_label(done);
    }

    fn x64_deferred_overflow(&mut self, condition: u8, taken: DynamicLabel) {
        let logical = self.code.new_dynamic_label();
        let sub = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 7; cmp w16, 2);
        self.native_condition(8, logical);
        dynasm!(self.code; .arch aarch64; eor x16, x19, x20);
        self.x64_bit_condition(22, 0, false, sub);
        dynasm!(self.code; .arch aarch64; mvn x16, x16; =>sub;
            eor x17, x19, x21; and x16, x16, x17);
        if condition >= 12 {
            dynasm!(self.code; .arch aarch64; eor x16, x16, x21);
        }
        self.x64_deferred_sign(16, condition & 1 == 0, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>logical);
        if condition >= 12 {
            self.x64_deferred_sign(21, condition & 1 == 0, taken);
        } else if condition == 1 {
            dynasm!(self.code; .arch aarch64; b =>taken);
        }
        self.code.dynamic_label(done);
    }

    fn x64_deferred_carry(&mut self, condition: u8, taken: DynamicLabel) {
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

    #[expect(
        clippy::useless_conversion,
        reason = "dynasm dynamic register operands generate conversions"
    )]
    fn x64_deferred_compare(&mut self, left: u8, right: u8, condition: u8, taken: DynamicLabel) {
        let narrow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 3, false, narrow);
        dynasm!(self.code; .arch aarch64; cmp X(left), X(right));
        self.native_condition(if condition == 2 { 3 } else { 2 }, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>narrow; cmp W(left), W(right));
        self.native_condition(if condition == 2 { 3 } else { 2 }, taken);
        self.code.dynamic_label(done);
    }
}
