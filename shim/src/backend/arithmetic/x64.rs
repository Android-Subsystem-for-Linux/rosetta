//! x64 唯一延迟记录与窄整数运算；已知条件仍消费真实 NZCV。
use super::*;
use crate::backend::KnownFlags;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn x64_binary(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        if left != 19 {
            dynasm!(self.code; .arch aarch64; mov x19, X(left));
        }
        if right != 20 {
            dynasm!(self.code; .arch aarch64; mov x20, X(right));
        }
        if matches!(width, Width::Byte | Width::Half) {
            self.x64_narrow(kind, width);
        } else {
            self.register_binary(kind, 21, 19, 20, width, true);
        }
        self.deferred_tag(kind.flag_tag(width));
        self.known_flags = Some(KnownFlags::Arithmetic(kind));
        if let Some(destination) = destination {
            self.write(destination, 21, width)?;
        }
        Ok(())
    }

    fn x64_narrow(&mut self, kind: Binary, width: Width) {
        let shift = 32 - u32::from(width.bits());
        // 对齐到 bit31 后的 N/Z/C/V 正好对应窄操作；第二次移位折入 ALU。
        // 此阶段始终受 BinaryCompletion 覆盖，x21 右移归位以前不得提交。
        dynasm!(self.code; .arch aarch64; lsl w16, w19, shift);
        match kind {
            Binary::Add => dynasm!(self.code; .arch aarch64; adds w21, w16, w20, LSL shift),
            Binary::Sub => dynasm!(self.code; .arch aarch64; subs w21, w16, w20, LSL shift),
            Binary::And => dynasm!(self.code; .arch aarch64; ands w21, w16, w20, LSL shift),
            Binary::Or => dynasm!(self.code; .arch aarch64; orr w21, w16, w20, LSL shift),
            Binary::Xor => dynasm!(self.code; .arch aarch64; eor w21, w16, w20, LSL shift),
        }
        if matches!(kind, Binary::Or | Binary::Xor) {
            dynasm!(self.code; .arch aarch64; tst w21, w21);
        }
        dynasm!(self.code; .arch aarch64; lsr w21, w21, shift);
    }

    /// 融合比较（[`Self::x64_flags_fused`]）：只设置 NZCV，延迟记录保持不变。
    pub(in crate::backend) fn x64_compare_nzcv(
        &mut self,
        operation: &Operation,
    ) -> Result<(), CompileError> {
        let &Operation::Binary {
            kind,
            left: Operand::Value(left),
            right: Operand::Value(right),
            width,
            ..
        } = operation
        else {
            unreachable!("validated fused compare");
        };
        let left = self.read(left, 16)?;
        if matches!(width, Width::Byte | Width::Half) {
            // 与 x64_narrow 相同：对齐到 bit31 后 NZCV 正好对应窄运算。
            let shift = 32 - u32::from(width.bits());
            let right = self.read(right, 17)?;
            dynasm!(self.code; .arch aarch64; lsl w16, W(left), shift);
            if kind == Binary::Sub {
                dynasm!(self.code; .arch aarch64; cmp w16, W(right), LSL shift);
            } else {
                dynasm!(self.code; .arch aarch64; tst w16, W(right), LSL shift);
            }
        } else if kind == Binary::Sub
            && let Value::Immediate(immediate) = right
            && immediate < 4096
            && left != 31
        {
            let wide = u32::from(width == Width::Double) << 31;
            // SUBS XZR/WZR, Xn, #imm
            self.code
                .push_u32(0x7100_001f | wide | ((immediate as u32) << 10) | (u32::from(left) << 5));
        } else {
            let right = self.read(right, 17)?;
            self.register_binary(kind, 31, left, right, width, true);
        }
        self.known_flags = Some(KnownFlags::Arithmetic(kind));
        Ok(())
    }

    /// 目的与操作数都在硬件寄存器里：直接计算目的，不建立延迟记录。
    pub(super) fn x64_binary_dead(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let Some(Register::Gpr(target)) = destination else {
            // 比较形式只写标志；标志已死，整条指令不产生代码。
            return Ok(());
        };
        let wide = width == Width::Double;
        match width {
            Width::Byte | Width::Half => {
                self.code.push_u32(
                    Self::x64_binary_opcode(kind, false)
                        | (u32::from(right) << 16)
                        | (u32::from(left) << 5)
                        | 16,
                );
                self.write(Register::Gpr(target), 16, width)
            }
            _ => {
                self.code.push_u32(
                    Self::x64_binary_opcode(kind, wide)
                        | (u32::from(right) << 16)
                        | (u32::from(left) << 5)
                        | u32::from(target),
                );
                Ok(())
            }
        }
    }

    /// ADD/SUB/AND/ORR/EOR（移位寄存器形式）的编码，含 32/64 位选择。
    fn x64_binary_opcode(kind: Binary, wide: bool) -> u32 {
        let base = match kind {
            Binary::Add => 0x0b00_0000,
            Binary::Sub => 0x4b00_0000,
            Binary::And => 0x0a00_0000,
            Binary::Or => 0x2a00_0000,
            Binary::Xor => 0x4a00_0000,
        };
        base | if wide { 1 << 31 } else { 0 }
    }
}
