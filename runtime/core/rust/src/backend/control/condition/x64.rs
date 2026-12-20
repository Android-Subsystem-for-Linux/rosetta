//! 已知直线标志使用 NZCV；任意入口只观察 canonical RFLAGS 或唯一延迟记录。
use super::*;
use crate::backend::KnownFlags;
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
        match self.known_flags {
            Some(KnownFlags::Arithmetic(kind)) => self.x64_known_condition(kind, condition, taken),
            Some(KnownFlags::FpCompare) => {
                if let Some(native) = Self::x64_fp_compare_condition(condition) {
                    self.native_condition(native, taken);
                } else if condition == 4 {
                    // ZF = Z | V（等于或无序）：两次条件分支均不改写 NZCV。
                    self.native_condition(0, taken);
                    self.native_condition(6, taken);
                } else if condition == 5 {
                    let done = self.code.new_dynamic_label();
                    self.native_condition(0, done);
                    self.native_condition(6, done);
                    dynasm!(self.code; .arch aarch64; b =>taken);
                    self.code.dynamic_label(done);
                } else {
                    // NZCV 未被比较后的提交改写；其余条件直接读已提交的 RFLAGS。
                    self.load64(16, Frame::FLAGS);
                    self.x64_materialized_condition(condition, taken);
                }
            }
            None => {
                let deferred = self.code.new_dynamic_label();
                let done = self.code.new_dynamic_label();
                self.zero_condition(22, true, true, deferred);
                self.load64(16, Frame::FLAGS);
                self.x64_materialized_condition(condition, taken);
                dynasm!(self.code; .arch aarch64; b =>done; =>deferred);
                self.x64_deferred_condition(condition, taken);
                self.code.dynamic_label(done);
            }
        }
        Ok(())
    }

    /// 已知前驱（整数运算或 FP 比较）能否用一条 A64 条件表达该 x86 条件。
    pub(in crate::backend) fn x64_known_native_condition(&self, condition: u8) -> Option<u8> {
        match self.known_flags? {
            KnownFlags::Arithmetic(kind) => Self::x64_nzcv_condition(kind, condition),
            KnownFlags::FpCompare => Self::x64_fp_compare_condition(condition),
        }
    }

    /// FP 比较后 NZCV 就是 FCMP 结果：CF=N|V、PF=V、ZF=V|Z。JB/JAE/JBE/JA/JP/JNP
    /// 六个条件可直接映射为单条 A64 条件（LT/GE/LE/GT/VS/VC）；JE/JNE 需组合 Z|V。
    pub(in crate::backend) fn x64_fp_compare_condition(condition: u8) -> Option<u8> {
        Some(match condition {
            2 => 11,
            3 => 10,
            6 => 13,
            7 => 12,
            10 => 6,
            11 => 7,
            _ => return None,
        })
    }

    fn x64_known_condition(&mut self, kind: Binary, condition: u8, taken: DynamicLabel) {
        if let Some(native) = Self::x64_nzcv_condition(kind, condition) {
            self.native_condition(native, taken);
            return;
        }
        match condition {
            2 | 3 | 6 | 7 => self.x64_known_unsigned(kind, condition, taken),
            10 | 11 => self.x64_native_parity_condition(condition, taken),
            _ => unreachable!("validated x64 condition"),
        }
    }

    /// 仅返回一条 A64 条件即可表达的谓词；ADD 的 CF|ZF 和 PF 仍需组合求值。
    pub(in crate::backend) fn x64_nzcv_condition(kind: Binary, condition: u8) -> Option<u8> {
        let arithmetic = matches!(kind, Binary::Add | Binary::Sub);
        Some(match condition {
            0 | 1 => 6 | (condition & 1),
            2 | 3 if arithmetic => (if kind == Binary::Sub { 3 } else { 2 }) ^ (condition & 1),
            4 | 5 => condition & 1,
            6 | 7 if kind == Binary::Sub => 9 ^ (condition & 1),
            6 | 7 if !arithmetic => condition & 1,
            8 | 9 => 4 | (condition & 1),
            12 | 13 => 11 ^ (condition & 1),
            14 | 15 => 13 ^ (condition & 1),
            _ => return None,
        })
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
        self.x64_bit_condition(22, 8, true, bitcount);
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
