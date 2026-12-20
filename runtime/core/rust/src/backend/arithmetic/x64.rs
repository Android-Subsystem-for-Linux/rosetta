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

    /// 融合比较（[`Self::x64_flags_fused`]）：只设置 NZCV，延迟记录保持不变。内存操作数
    /// 先读入 x24；返回 `false` 表示常数非规范地址已直接发射 `#GP`，不建立融合恢复状态。
    pub(in crate::backend) fn x64_compare_nzcv(
        &mut self,
        instruction: &Instruction,
    ) -> Result<bool, CompileError> {
        let Operation::Binary {
            kind,
            left,
            right,
            width,
            ..
        } = instruction.operation
        else {
            unreachable!("validated fused compare");
        };
        let (left, right) = match (left, right) {
            (Operand::Value(left), Operand::Value(right)) => (self.read(left, 16)?, right),
            (Operand::Memory(address), Operand::Value(right)) => {
                if self.x64_constant_fault(instruction, address, u16::from(width.bits() / 8))? {
                    return Ok(false);
                }
                self.x64_load_source(instruction, address, width, 24)?;
                (24, right)
            }
            (Operand::Value(left), Operand::Memory(address)) => {
                if self.x64_constant_fault(instruction, address, u16::from(width.bits() / 8))? {
                    return Ok(false);
                }
                self.x64_load_source(instruction, address, width, 24)?;
                let left = self.read(left, 16)?;
                self.x64_compare_registers(kind, left, 24, width);
                self.known_flags = Some(KnownFlags::Arithmetic(kind));
                return Ok(true);
            }
            _ => unreachable!("validated fused compare"),
        };
        if matches!(width, Width::Byte | Width::Half) {
            self.x64_narrow_compare(kind, left, right, width)?;
        } else if let Value::Immediate(immediate) = right
            && left != 31
            && let Some(word) = Self::x64_immediate_nzcv(kind, immediate, width)
        {
            // SUBS/ADDS(CMN)/ANDS(TST) XZR/WZR, Xn/Wn, #imm
            self.code.push_u32(word | (u32::from(left) << 5) | 31);
        } else {
            let right = self.read(right, 17)?;
            self.register_binary(kind, 31, left, right, width, true);
        }
        self.known_flags = Some(KnownFlags::Arithmetic(kind));
        Ok(true)
    }

    /// 非相邻融合比较的精确恢复描述：内存源取 `x24`，寄存器/立即数源取当前 Frame/常数。
    pub(in crate::backend) fn x64_compare_completion(operation: &Operation) -> BinaryCompletion {
        let Operation::Binary {
            kind,
            left,
            right,
            width,
            ..
        } = *operation
        else {
            unreachable!("validated fused compare");
        };
        let location = |operand| match operand {
            Operand::Memory(_) => Location::Hardware(24),
            Operand::Value(value) => value.into(),
        };
        BinaryCompletion {
            kind,
            destination: None,
            left: location(left),
            right: location(right),
            width,
            flags: Flags::X64,
        }
    }

    /// 窄 CMP/TEST：与 x64_narrow 相同，对齐到 bit31 后 NZCV 正好对应窄运算。TEST 的
    /// 立即数可编码时直接 TST：立即数最高位为 0 则结果的符号位必为 0，左操作数不必对齐。
    fn x64_narrow_compare(
        &mut self,
        kind: Binary,
        left: u8,
        right: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let shift = 32 - u32::from(width.bits());
        if kind == Binary::And
            && let Value::Immediate(immediate) = right
        {
            let immediate = immediate & width.mask();
            let aligned = immediate >> (width.bits() - 1) != 0;
            let pattern = if aligned {
                (immediate as u32) << shift
            } else {
                immediate as u32
            };
            if let Some(encoded) = dynasmrt::aarch64::encode_logical_immediate_32bit(pattern) {
                let source = if aligned {
                    dynasm!(self.code; .arch aarch64; lsl w16, W(left), shift);
                    16
                } else {
                    left
                };
                // ANDS WZR, Wn, #imm
                self.code
                    .push_u32(0x7200_001f | (u32::from(encoded) << 10) | (u32::from(source) << 5));
                return Ok(());
            }
        }
        let right = self.read(right, 17)?;
        self.x64_compare_registers(kind, left, right, width);
        Ok(())
    }

    /// 两个原生寄存器的 CMP/TEST，只设置 NZCV；窄宽度先对齐到 bit31。
    fn x64_compare_registers(&mut self, kind: Binary, left: u8, right: u8, width: Width) {
        if !matches!(width, Width::Byte | Width::Half) {
            self.register_binary(kind, 31, left, right, width, true);
            return;
        }
        let shift = 32 - u32::from(width.bits());
        dynasm!(self.code; .arch aarch64; lsl w16, W(left), shift);
        if kind == Binary::Sub {
            dynasm!(self.code; .arch aarch64; cmp w16, W(right), LSL shift);
        } else {
            dynasm!(self.code; .arch aarch64; tst w16, W(right), LSL shift);
        }
    }

    /// 融合生产者（[`Self::x64_flags_fused`]）：结果直接写目的，NZCV 交给消费者，
    /// 延迟记录不更新。返回消费者前持续生效的基础恢复布局，由结果与右操作数重建记录。
    pub(in crate::backend) fn x64_produce_nzcv(
        &mut self,
        instruction: &Instruction,
    ) -> Result<Layout, CompileError> {
        let Operation::Binary {
            kind,
            destination: Some(BinaryDestination::Register(destination @ Register::Gpr(target))),
            left: Operand::Value(left),
            right: Operand::Value(right),
            width,
            flags,
        } = instruction.operation
        else {
            unreachable!("validated fused producer");
        };
        // 本条被打断时按原操作数完成，与普通寄存器 ALU 相同。
        let completion = self.layout(Layout {
            complete_binary: Some(Box::new(BinaryCompletion {
                kind,
                destination: Some(destination),
                left: left.into(),
                right: right.into(),
                width,
                flags,
            })),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), completion, false);
        let rebuilt_layout = Layout {
            x64_flags: Some(Box::new(X64FlagsResult {
                kind,
                width,
                result: Location::Frame(destination),
                right: right.into(),
            })),
            ..Layout::default()
        };
        let rebuilt = self.layout(rebuilt_layout.clone());
        let logical = matches!(kind, Binary::Or | Binary::Xor);
        if let Value::Immediate(immediate) = right
            && let Some(word) = Self::x64_immediate_nzcv(kind, immediate, width)
        {
            self.code
                .push_u32(word | (u32::from(target) << 5) | u32::from(target));
        } else {
            let right = self.read(right, 17)?;
            self.register_binary(kind, target, target, right, width, !logical);
        }
        // 目的已写：此后（OR/XOR 的 TST、中间指令与消费者）被打断都由结果重建记录。
        self.checkpoint(Pc::Guest(instruction.next_pc()), rebuilt, false);
        if logical {
            self.register_binary(Binary::And, 31, target, target, width, true);
        }
        self.known_flags = Some(KnownFlags::Arithmetic(kind));
        Ok(rebuilt_layout)
    }

    /// 立即数形式的运算（Rn/Rd 待填）：ADD/SUB/AND 设标志，OR/XOR 不设（之后另需
    /// TST）。先判正 12 位/左移 12 位（保证 `k == 0` 走 `SUBS #0`），再判负值翻转加减：
    /// `ADDS r,#-k` 与 `SUBS r,#k`（`1 <= k < 2^24`）的 NZCV 完全相同。
    fn x64_immediate_nzcv(kind: Binary, immediate: u64, width: Width) -> Option<u32> {
        let wide = width == Width::Double;
        let sf = u32::from(wide) << 31;
        let value = immediate & width.mask();
        let negated = value.wrapping_neg() & width.mask();
        let imm12 = |amount: u64| {
            if amount < 4096 {
                Some((amount as u32, 0u32))
            } else if amount & 0xfff == 0 && amount < (1 << 24) {
                Some(((amount >> 12) as u32, 1u32))
            } else {
                None
            }
        };
        let add_sub = |add: bool, amount: u32, shift: u32| {
            sf | if add { 0x3100_0000 } else { 0x7100_0000 } | (shift << 22) | (amount << 10)
        };
        match kind {
            Binary::Add | Binary::Sub => {
                if let Some((amount, shift)) = imm12(value) {
                    Some(add_sub(kind == Binary::Add, amount, shift))
                } else if let Some((amount, shift)) = imm12(negated) {
                    Some(add_sub(kind == Binary::Sub, amount, shift))
                } else {
                    None
                }
            }
            Binary::And | Binary::Or | Binary::Xor => {
                let encoded = if wide {
                    dynasmrt::aarch64::encode_logical_immediate_64bit(value)
                } else {
                    dynasmrt::aarch64::encode_logical_immediate_32bit(value as u32)
                }?;
                let opcode = match kind {
                    Binary::And => 0x7200_0000,
                    Binary::Or => 0x3200_0000,
                    _ => 0x5200_0000,
                };
                Some(sf | opcode | (u32::from(encoded) << 10))
            }
        }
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
    pub(super) fn x64_binary_opcode(kind: Binary, wide: bool) -> u32 {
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
