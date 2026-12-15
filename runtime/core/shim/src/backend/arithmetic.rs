//! 共享整数运算与延迟标志位发射。

mod memory;
mod x64;

use super::{CompileError, Compiler};
use crate::backend::KnownFlags;
use crate::{
    ir::*,
    recovery::{BinaryCompletion, Layout, Location, Pc, X64FlagsResult},
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn binary(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        let Operation::Binary {
            kind,
            destination,
            left,
            right,
            width,
            flags,
        } = instruction.operation
        else {
            unreachable!("Binary dispatcher");
        };
        if let (Operand::Value(left), Operand::Value(right)) = (left, right) {
            let destination = match destination {
                Some(BinaryDestination::Register(register)) => Some(register),
                None => None,
                Some(BinaryDestination::LeftMemory) => return Err(CompileError::Register),
            };
            let layout = self.layout(Layout {
                complete_binary: Some(Box::new(BinaryCompletion {
                    kind,
                    destination,
                    left: left.into(),
                    right: right.into(),
                    width,
                    flags,
                })),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
            return self.binary_values(kind, destination, left, right, width, flags);
        }
        if self.isa != crate::source::Isa::X64 || flags != Flags::X64 {
            return Err(CompileError::Unsupported(
                "memory ALU requires x64 flag semantics",
            ));
        }
        self.memory_binary(instruction, kind, destination, left, right, width)
    }

    fn binary_values(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: Value,
        right: Value,
        width: Width,
        flags: Flags,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) && flags != Flags::X64 {
            return Err(CompileError::Unsupported("narrow non-x64 ALU"));
        }
        if self.stack_arithmetic(kind, destination, left, right, width, flags)? {
            return Ok(());
        }
        if flags != Flags::X64
            && self.immediate_binary(kind, destination, left, right, width, flags)?
        {
            return Ok(());
        }
        if flags == Flags::X64 && self.x64_flags_dead {
            if destination.is_none() {
                return Ok(());
            }
            if self.x64_immediate_binary_dead(kind, destination, left, right, width)? {
                return Ok(());
            }
            let left = self.read(left, 16)?;
            let right = self.read(right, 17)?;
            return self.x64_binary_dead(kind, destination, left, right, width);
        }
        if flags == Flags::X64
            && matches!(kind, Binary::And | Binary::Or | Binary::Xor)
            && matches!(width, Width::Word | Width::Double)
        {
            let left = self.read(left, 16)?;
            let right = self.read(right, 17)?;
            self.register_binary(kind, 21, left, right, width, true);
            self.deferred_tag(kind.flag_tag(width));
            self.known_flags = Some(KnownFlags::Arithmetic(kind));
            if let Some(destination) = destination {
                self.write(destination, 21, width)?;
            }
            return Ok(());
        }
        // 纯寄存器运算由BinaryCompletion完成冷恢复，不需要保留旧延迟记录。
        let (left_scratch, right_scratch) = if flags == Flags::X64 {
            (19, 20)
        } else {
            (16, 17)
        };
        let left = self.read(left, left_scratch)?;
        let right = self.read(right, right_scratch)?;
        if flags == Flags::X64 {
            return self.x64_binary(kind, destination, left, right, width);
        }
        self.register_binary(kind, 16, left, right, width, flags != Flags::Preserve);
        if let Some(destination) = destination {
            self.write(destination, 16, width)?;
        }
        Ok(())
    }

    /// 标志已死的 32/64 位 x64 立即数 ALU：直接发射单条非标志 `ADD`/`SUB`/`AND`/`ORR`/`EOR`。
    fn x64_immediate_binary_dead(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: Value,
        right: Value,
        width: Width,
    ) -> Result<bool, CompileError> {
        let (Value::Immediate(immediate), Some(Register::Gpr(target))) = (right, destination)
        else {
            return Ok(false);
        };
        if !matches!(width, Width::Word | Width::Double) || target >= 16 {
            return Ok(false);
        }
        let wide = width == Width::Double;
        let sf = u32::from(wide) << 31;
        let value = immediate & width.mask();
        let word = match kind {
            Binary::Add | Binary::Sub => {
                let imm12 = |amount: u64| {
                    if amount < 4096 {
                        Some((amount as u32, 0u32))
                    } else if amount & 0xfff == 0 && amount < (1 << 24) {
                        Some(((amount >> 12) as u32, 1u32))
                    } else {
                        None
                    }
                };
                let negated = value.wrapping_neg() & width.mask();
                let (add, amount, shift) = if let Some((amount, shift)) = imm12(value) {
                    (kind == Binary::Add, amount, shift)
                } else if let Some((amount, shift)) = imm12(negated) {
                    (kind == Binary::Sub, amount, shift)
                } else {
                    return Ok(false);
                };
                let op = if add { 0x1100_0000 } else { 0x5100_0000 };
                sf | op | (shift << 22) | (amount << 10)
            }
            Binary::And | Binary::Or | Binary::Xor => {
                let Some(encoded) = (if wide {
                    dynasmrt::aarch64::encode_logical_immediate_64bit(value)
                } else {
                    dynasmrt::aarch64::encode_logical_immediate_32bit(value as u32)
                }) else {
                    return Ok(false);
                };
                let op = match kind {
                    Binary::And => 0x1200_0000,
                    Binary::Or => 0x3200_0000,
                    _ => 0x5200_0000,
                };
                sf | op | (u32::from(encoded) << 10)
            }
        };
        let mut source = self.read(left, 16)?;
        if source == 31 && matches!(kind, Binary::Add | Binary::Sub) {
            self.constant(16, 0);
            source = 16;
        }
        self.code
            .push_u32(word | (u32::from(source) << 5) | u32::from(target));
        Ok(true)
    }

    /// ADD/SUB 的 12 位立即数（可左移 12 位）一条完成；目的是保留寄存器时先在 X16
    /// 计算再写回，XZR 目的（CMP/CMN）只设标志。
    fn immediate_binary(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: Value,
        right: Value,
        width: Width,
        flags: Flags,
    ) -> Result<bool, CompileError> {
        let Value::Immediate(immediate) = right else {
            return Ok(false);
        };
        let (field, shift) = if immediate < 1 << 12 {
            (immediate, 0)
        } else if immediate & 0xfff == 0 && immediate < 1 << 24 {
            (immediate >> 12, 1)
        } else {
            return Ok(false);
        };
        let set = flags == Flags::A64;
        let (result, write) = match destination {
            Some(Register::Zero) if set => (31, None),
            Some(destination @ Register::Gpr(_)) => match self.hardware_register(destination) {
                Some(index) => (index, None),
                None => (16, Some(destination)),
            },
            _ => return Ok(false),
        };
        if !matches!(kind, Binary::Add | Binary::Sub) {
            return Ok(false);
        }
        let mut source = self.read(left, 16)?;
        if source == 31 {
            self.constant(16, 0);
            source = 16;
        }
        // ADD/ADDS/SUB/SUBS (immediate)：Rn 与非标志形式的 Rd 是 SP 编号 31。
        self.code.push_u32(
            u32::from(width == Width::Double) << 31
                | u32::from(kind == Binary::Sub) << 30
                | u32::from(set) << 29
                | 0x1100_0000
                | shift << 22
                | (field as u32) << 10
                | u32::from(source) << 5
                | u32::from(result),
        );
        if let Some(destination) = write {
            self.write(destination, 16, width)?;
        } else if source != 16 {
            self.preserve_a64_mapped_base((result != 31).then_some(result));
        }
        Ok(true)
    }

    fn register_binary(&mut self, kind: Binary, result: u8, a: u8, b: u8, width: Width, set: bool) {
        let wide = width == Width::Double;
        match (kind, wide, set) {
            (Binary::Add, true, true) => {
                dynasm!(self.code; .arch aarch64; adds X(result), X(a), X(b))
            }
            (Binary::Add, false, true) => {
                dynasm!(self.code; .arch aarch64; adds W(result), W(a), W(b))
            }
            (Binary::Add, true, false) => {
                dynasm!(self.code; .arch aarch64; add X(result), X(a), X(b))
            }
            (Binary::Add, false, false) => {
                dynasm!(self.code; .arch aarch64; add W(result), W(a), W(b))
            }
            (Binary::Sub, true, true) => {
                dynasm!(self.code; .arch aarch64; subs X(result), X(a), X(b))
            }
            (Binary::Sub, false, true) => {
                dynasm!(self.code; .arch aarch64; subs W(result), W(a), W(b))
            }
            (Binary::Sub, true, false) => {
                dynasm!(self.code; .arch aarch64; sub X(result), X(a), X(b))
            }
            (Binary::Sub, false, false) => {
                dynasm!(self.code; .arch aarch64; sub W(result), W(a), W(b))
            }
            (Binary::And, true, true) => {
                dynasm!(self.code; .arch aarch64; ands X(result), X(a), X(b))
            }
            (Binary::And, false, true) => {
                dynasm!(self.code; .arch aarch64; ands W(result), W(a), W(b))
            }
            (Binary::And, true, false) => {
                dynasm!(self.code; .arch aarch64; and X(result), X(a), X(b))
            }
            (Binary::And, false, false) => {
                dynasm!(self.code; .arch aarch64; and W(result), W(a), W(b))
            }
            (Binary::Or, true, _) => dynasm!(self.code; .arch aarch64; orr X(result), X(a), X(b)),
            (Binary::Or, false, _) => dynasm!(self.code; .arch aarch64; orr W(result), W(a), W(b)),
            (Binary::Xor, true, _) => dynasm!(self.code; .arch aarch64; eor X(result), X(a), X(b)),
            (Binary::Xor, false, _) => dynasm!(self.code; .arch aarch64; eor W(result), W(a), W(b)),
        }
        if set && matches!(kind, Binary::Or | Binary::Xor) {
            if wide {
                dynasm!(self.code; .arch aarch64; tst X(result), X(result));
            } else {
                dynasm!(self.code; .arch aarch64; tst W(result), W(result));
            }
        }
    }

    /// 64 位、不设标志的 SP 加减：B + SP 的仿射关系不变，SP 自身直接加减，
    /// 与普通 GPR 之间只换算一次。设标志或 32 位形式必须用逻辑值，走通用路径。
    fn stack_arithmetic(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: Value,
        right: Value,
        width: Width,
        flags: Flags,
    ) -> Result<bool, CompileError> {
        let (Value::Immediate(immediate), Width::Double, Flags::Preserve, Some(destination)) =
            (right, width, flags, destination)
        else {
            return Ok(false);
        };
        let sp_source = left == Value::Register(Register::Sp);
        if destination != Register::Sp && !sp_source {
            return Ok(false);
        }
        let (imm12, shift) = if immediate < 4096 {
            (immediate as u32, 0)
        } else if immediate.is_multiple_of(4096) && immediate >> 12 < 4096 {
            ((immediate >> 12) as u32, 1)
        } else {
            return Ok(false);
        };
        let operation = match kind {
            Binary::Add => 0x9100_0000,
            Binary::Sub => 0xd100_0000,
            _ => return Ok(false),
        } | (shift << 22)
            | (imm12 << 10);
        if sp_source && destination == Register::Sp {
            // ADD/SUB SP, SP, #imm keeps its original single instruction.
            self.code.push_u32(operation | (31 << 5) | 31);
            self.preserve_a64_mapped_base(None);
        } else if sp_source {
            let target = match destination {
                Register::Gpr(index)
                    if !Self::reserved(index) && self.aliased(destination).is_none() =>
                {
                    index
                }
                _ => 16,
            };
            // ADD/SUB Xt, SP, #imm yields B + result; one SUB returns it to logical.
            if immediate != 0 {
                self.code
                    .push_u32(operation | (31 << 5) | u32::from(target));
                dynasm!(self.code; .arch aarch64; sub X(target), X(target), x27);
            } else {
                self.read(left, target)?;
            }
            self.write(destination, target, Width::Double)?;
            if target != 16 {
                self.preserve_a64_mapped_base(Some(target));
            }
        } else {
            let mut source = self.read(left, 16)?;
            if source == 31 {
                // Rn=31 would encode SP, not XZR.
                self.constant(16, 0);
                source = 16;
            }
            if immediate != 0 {
                self.code
                    .push_u32(operation | (u32::from(source) << 5) | 16);
                source = 16;
            }
            self.write(Register::Sp, source, Width::Double)?;
        }
        Ok(true)
    }
}
