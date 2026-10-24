//! 已知直线标志使用 NZCV；任意入口只观察 canonical RFLAGS 或唯一延迟记录。
use super::*;
use crate::state::Frame;

impl Compiler {
    pub(super) fn x64_condition(
        &mut self,
        condition: u8,
        taken: DynamicLabel,
    ) -> Result<(), CompileError> {
        if condition > 15 {
            return Err(CompileError::Unsupported("x64 condition code"));
        }
        if let Some(kind) = self.known_flags {
            self.x64_known_condition(kind, condition, taken);
        } else {
            let deferred = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            self.zero_condition(22, true, true, deferred);
            self.load64(16, Frame::FLAGS);
            self.x64_materialized_condition(condition, taken);
            dynasm!(self.code; .arch aarch64; b =>done; =>deferred);
            self.x64_deferred_condition(condition, taken);
            self.code.dynamic_label(done);
        }
        Ok(())
    }

    fn x64_known_condition(&mut self, kind: Binary, condition: u8, taken: DynamicLabel) {
        match condition {
            0 => self.native_condition(6, taken),
            1 => self.native_condition(7, taken),
            2 | 3 | 6 | 7 => self.x64_known_unsigned(kind, condition, taken),
            4 => self.native_condition(0, taken),
            5 => self.native_condition(1, taken),
            8 => self.native_condition(4, taken),
            9 => self.native_condition(5, taken),
            10 | 11 => self.x64_parity_condition(condition, taken),
            12 => self.native_condition(11, taken),
            13 => self.native_condition(10, taken),
            14 => self.native_condition(13, taken),
            15 => self.native_condition(12, taken),
            _ => unreachable!("validated x64 condition"),
        }
    }

    fn x64_known_unsigned(&mut self, kind: Binary, condition: u8, taken: DynamicLabel) {
        let carry = if kind == Binary::Sub { 3 } else { 2 };
        let arithmetic = matches!(kind, Binary::Add | Binary::Sub);
        match condition {
            2 | 3 if arithmetic => self.native_condition(carry ^ (condition & 1), taken),
            2 => {}
            3 => dynasm!(self.code; .arch aarch64; b =>taken),
            6 => {
                if arithmetic {
                    self.native_condition(carry, taken);
                }
                self.native_condition(0, taken);
            }
            7 => {
                let done = self.code.new_dynamic_label();
                if arithmetic {
                    self.native_condition(carry, done);
                }
                self.native_condition(1, taken);
                self.code.dynamic_label(done);
            }
            _ => unreachable!("unsigned x64 condition"),
        }
    }

    pub(super) fn x64_materialized_condition(&mut self, condition: u8, taken: DynamicLabel) {
        let bit = match condition / 2 {
            0 => 11,
            1 => 0,
            2 => 6,
            3 => {
                dynasm!(self.code; .arch aarch64; orr x16, x16, x16, LSR 6);
                0
            }
            4 => 7,
            5 => 2,
            6 => {
                dynasm!(self.code; .arch aarch64; eor x16, x16, x16, LSR 4);
                7
            }
            7 => {
                dynasm!(self.code; .arch aarch64; eor x17, x16, x16, LSR 4; orr x16, x17, x16, LSL 1);
                7
            }
            _ => unreachable!("validated x64 condition"),
        };
        self.x64_bit_condition(16, bit, condition & 1 == 0, taken);
    }

    pub(super) fn x64_parity_condition(&mut self, condition: u8, taken: DynamicLabel) {
        let bitcount = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and w16, w22, 0x100);
        self.zero_condition(16, false, true, bitcount);
        self.x64_native_parity_condition(condition, taken);
        dynasm!(self.code; .arch aarch64; b =>done; =>bitcount);
        self.x64_bitcount_parity(condition, taken);
        self.code.dynamic_label(done);
    }

    pub(super) fn x64_native_parity_condition(&mut self, condition: u8, taken: DynamicLabel) {
        dynasm!(self.code; .arch aarch64; eor x16, x21, x21, LSR 4; eor x16, x16, x16, LSR 2; eor x16, x16, x16, LSR 1);
        self.x64_bit_condition(16, 0, condition == 11, taken);
    }

    pub(in crate::backend) fn x64_bit_condition(
        &mut self,
        register: u8,
        bit: u8,
        nonzero: bool,
        taken: DynamicLabel,
    ) {
        self.conditional_branch(
            ConditionalBranch::Bit {
                register,
                bit,
                nonzero,
            },
            taken,
        );
    }
}
