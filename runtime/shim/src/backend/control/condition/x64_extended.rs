//! 旋转、ADC/SBB、双移位记录只计算条件实际需要的位；不写回 RFLAGS 或延迟记录。
#![expect(
    clippy::absurd_extreme_comparisons,
    clippy::eq_op,
    reason = "dynasm 的动态位域位置与常数 width=1 会展开恒定的范围检查和 1-1"
)]

use super::*;
use dynasmrt::DynasmApi;

impl Compiler {
    /// x17 接收 8/16/32/64，x16 是常数暂存；不改变 NZCV。
    pub(super) fn x64_record_bits(&mut self) {
        dynasm!(self.code; .arch aarch64; ubfx w17, w22, 3, 2; mov w16, 8; lslv w17, w16, w17);
    }

    /// 低 width 位左对齐后做无符号比较；LSLV 对 64 取模使完整宽度无需分支。
    #[expect(
        clippy::useless_conversion,
        reason = "dynasm dynamic record register operands generate conversions"
    )]
    pub(super) fn x64_record_compare(&mut self, left: u8, right: u8) {
        self.x64_record_bits();
        dynasm!(self.code; .arch aarch64; neg x17, x17; lslv x16, X(left), x17; lslv x17, X(right), x17; cmp x16, x17);
    }

    fn x64_result_flags(&mut self, flags: u64) {
        if flags & (ZF | SF) != 0 {
            self.x64_record_bits();
            dynasm!(self.code; .arch aarch64; neg x17, x17; lslv x17, x21, x17);
            if flags & ZF != 0 {
                dynasm!(self.code; .arch aarch64; cmp x17, 0; cset x16, eq; lsl x16, x16, 6);
            } else {
                dynasm!(self.code; .arch aarch64; mov x16, xzr);
            }
            if flags & SF != 0 {
                dynasm!(self.code; .arch aarch64; lsr x17, x17, 63; lsl x17, x17, 7; orr x16, x16, x17);
            }
        } else {
            dynasm!(self.code; .arch aarch64; mov x16, xzr);
        }
        self.x64_append_parity(flags);
    }

    fn x64_append_parity(&mut self, flags: u64) {
        if flags & PF != 0 {
            dynasm!(self.code; .arch aarch64;
                eor x17, x21, x21, LSR 4; eor x17, x17, x17, LSR 2;
                eor x17, x17, x17, LSR 1; and x17, x17, 1; eor x17, x17, 1;
                lsl x17, x17, 2; orr x16, x16, x17);
        }
    }

    fn x64_append_result_flags_width(&mut self, flags: u64, width: Width) {
        if flags & ZF != 0 {
            match width {
                Width::Double => dynasm!(self.code; .arch aarch64; cmp x21, 0),
                Width::Word => dynasm!(self.code; .arch aarch64; cmp w21, 0),
                _ => dynasm!(self.code; .arch aarch64; and x17, x21, width.mask(); cmp x17, 0),
            }
            dynasm!(self.code; .arch aarch64; cset x17, eq; lsl x17, x17, 6; orr x16, x16, x17);
        }
        if flags & SF != 0 {
            dynasm!(self.code; .arch aarch64; ubfx x17, x21, u32::from(width.bits() - 1), 1; lsl x17, x17, 7; orr x16, x16, x17);
        }
    }

    fn x64_append_result_flags(&mut self, flags: u64) {
        if flags & (ZF | SF) != 0 {
            self.x64_deferred_width(|compiler, width| {
                compiler.x64_append_result_flags_width(flags, width)
            });
        }
        self.x64_append_parity(flags);
    }

    /// x17 的原始 OF 表达式只在对应位宽的符号位有意义。
    fn x64_pack_overflow(&mut self, flags: u64) {
        self.x64_deferred_width(|compiler, width| {
            dynasm!(compiler.code; .arch aarch64; ubfx x16, x17, u32::from(width.bits() - 1), 1; lsl x16, x16, 11);
            compiler.x64_append_result_flags_width(flags, width);
        });
        self.x64_append_parity(flags);
    }

    pub(super) fn x64_carry_deferred_flags(&mut self, flags: u64) {
        if flags & (CF | OF) == 0 {
            self.x64_result_flags(flags);
            return;
        }
        let subtract = self.code.new_dynamic_label();
        if flags & CF != 0 {
            let compared = self.code.new_dynamic_label();
            self.x64_bit_condition(22, 5, true, subtract);
            self.x64_record_compare(21, 19);
            dynasm!(self.code; .arch aarch64; b =>compared; =>subtract);
            self.x64_record_compare(19, 20);
            self.code.dynamic_label(compared);
            let old_carry = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            self.x64_bit_condition(22, 6, true, old_carry);
            dynasm!(self.code; .arch aarch64; cset x16, cc; b =>done; =>old_carry; cset x16, ls; =>done);
            self.x64_append_result_flags(flags);
        } else {
            dynasm!(self.code; .arch aarch64; eor x16, x19, x20);
            self.x64_bit_condition(22, 5, true, subtract);
            dynasm!(self.code; .arch aarch64; mvn x16, x16; =>subtract; eor x17, x19, x21; and x17, x16, x17);
            self.x64_pack_overflow(flags);
        }
    }

    pub(super) fn x64_double_shift_deferred_flags(&mut self, flags: u64) {
        if flags & (CF | OF) == 0 {
            self.x64_result_flags(flags);
        } else if flags & CF != 0 {
            self.x64_record_bits();
            dynasm!(self.code; .arch aarch64; mov x16, x17; and x17, x20, 0x3f; cmp x17, x16; csel x17, x17, x16, ls);
            let right = self.code.new_dynamic_label();
            let shift = self.code.new_dynamic_label();
            self.x64_bit_condition(22, 5, true, right);
            dynasm!(self.code; .arch aarch64; sub x17, x16, x17; b =>shift; =>right; sub x17, x17, 1; =>shift;
                lsrv x16, x19, x17; and x16, x16, 1);
            self.x64_append_result_flags(flags);
        } else {
            let formed = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64; and x17, x20, 0x3f; cmp x17, 1; mov x17, xzr; b.ne =>formed;
                eor x17, x19, x21; =>formed);
            self.x64_pack_overflow(flags);
        }
    }

    pub(super) fn x64_rotate_deferred_flags(&mut self, flags: u64) {
        if flags & CF != 0 {
            self.x64_deferred_rotate_carry();
        } else if flags & OF != 0 {
            let zero = self.code.new_dynamic_label();
            let right = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            self.x64_bit_condition(20, 6, false, zero);
            self.x64_bit_condition(22, 5, true, right);
            self.x64_deferred_rotate_carry();
            // NZCV 暂存 CF，计算宽度与结果符号的指令均不写 NZCV。
            dynasm!(self.code; .arch aarch64; cmp x16, 0);
            self.x64_record_bits();
            dynasm!(self.code; .arch aarch64; sub x17, x17, 1; lsrv x16, x21, x17;
                cset x17, ne; eor x16, x16, x17; and x16, x16, 1; lsl x16, x16, 11; b =>done; =>right);
            self.x64_record_bits();
            dynasm!(self.code; .arch aarch64; sub x17, x17, 2; lsrv x16, x21, x17;
                eor x16, x16, x16, LSR 1; and x16, x16, 1; lsl x16, x16, 11; b =>done;
                =>zero; mov x16, xzr; =>done);
        } else {
            dynasm!(self.code; .arch aarch64; mov x16, xzr);
        }
        let preserved = flags & (PF | ZF | SF);
        for bit in [2u32, 6, 7] {
            if preserved & (1 << bit) != 0 {
                dynasm!(self.code; .arch aarch64; ubfx x17, x20, bit + 8, 1; bfi x16, x17, bit, 1);
            }
        }
    }

    fn x64_deferred_rotate_carry(&mut self) {
        let plain = self.code.new_dynamic_label();
        let right = self.code.new_dynamic_label();
        let shift = self.code.new_dynamic_label();
        let old = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 6, false, plain);
        self.x64_record_bits();
        dynasm!(self.code; .arch aarch64; mov x16, x17; and x17, x20, 0x3f);
        self.zero_condition(17, true, false, old);
        dynasm!(self.code; .arch aarch64; cmp x17, x16; b.hi =>old);
        self.x64_bit_condition(22, 5, true, right);
        dynasm!(self.code; .arch aarch64; sub x17, x16, x17; b =>shift; =>right;
            sub x17, x17, 1; =>shift; lsrv x16, x19, x17; and x16, x16, 1; b =>done;
            =>old; ubfx x16, x20, 8, 1; b =>done; =>plain);
        let rotate_right = self.code.new_dynamic_label();
        self.x64_bit_condition(22, 5, true, rotate_right);
        dynasm!(self.code; .arch aarch64; and x16, x21, 1; b =>done; =>rotate_right);
        self.x64_record_bits();
        dynasm!(self.code; .arch aarch64; sub x17, x17, 1; lsrv x16, x21, x17; and x16, x16, 1; =>done);
    }
}
