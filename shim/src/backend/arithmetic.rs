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
                complete_binary: Some(BinaryCompletion {
                    kind,
                    destination,
                    left: left.into(),
                    right: right.into(),
                    width,
                    flags,
                }),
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
            if let (Binary::Add | Binary::Sub, Value::Immediate(immediate), Width::Double) =
                (kind, right, width)
                && immediate < 4096
                && let Some(destination) = destination
                && let Some(target) = self.hardware_register(destination)
            {
                let left = self.read(left, 16)?;
                let operation = if kind == Binary::Add {
                    0x9100_0000
                } else {
                    0xd100_0000
                };
                self.code.push_u32(
                    operation
                        | ((immediate as u32) << 10)
                        | (u32::from(left) << 5)
                        | u32::from(target),
                );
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

    fn immediate_binary(
        &mut self,
        kind: Binary,
        destination: Option<Register>,
        left: Value,
        right: Value,
        width: Width,
        flags: Flags,
    ) -> Result<bool, CompileError> {
        if matches!(kind, Binary::Add | Binary::Sub)
            && let Value::Immediate(immediate) = right
            && immediate < 4096
            && let Some(destination @ Register::Gpr(_)) = destination
            && let Some(destination) = self.hardware_register(destination)
        {
            let mut source = self.read(left, 16)?;
            if source == 31 {
                self.constant(16, 0);
                source = 16;
            }
            let immediate = immediate as u32;
            match (kind, width, flags) {
                (Binary::Add, Width::Double, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; adds X(destination), XSP(source), immediate)
                }
                (Binary::Add, Width::Word, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; adds W(destination), WSP(source), immediate)
                }
                (Binary::Add, Width::Double, _) => {
                    dynasm!(self.code; .arch aarch64; add XSP(destination), XSP(source), immediate)
                }
                (Binary::Add, Width::Word, _) => {
                    dynasm!(self.code; .arch aarch64; add WSP(destination), WSP(source), immediate)
                }
                (Binary::Sub, Width::Double, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; subs X(destination), XSP(source), immediate)
                }
                (Binary::Sub, Width::Word, Flags::A64) => {
                    dynasm!(self.code; .arch aarch64; subs W(destination), WSP(source), immediate)
                }
                (Binary::Sub, Width::Double, _) => {
                    dynasm!(self.code; .arch aarch64; sub XSP(destination), XSP(source), immediate)
                }
                (Binary::Sub, Width::Word, _) => {
                    dynasm!(self.code; .arch aarch64; sub WSP(destination), WSP(source), immediate)
                }
                _ => unreachable!("matched add/sub width"),
            }
            return Ok(true);
        }
        Ok(false)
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
