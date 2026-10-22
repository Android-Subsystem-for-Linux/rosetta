//! 地址型 cache 指令保持真实访问效果；只有 IC/ISB 交付运行时维护边界。

use super::{CompileError, Compiler};
use crate::{ir::*, recovery::Pc, source::Isa};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn cache(
        &mut self,
        instruction: &Instruction,
        kind: CacheOp,
        address: Register,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 || !matches!(address, Register::Gpr(0..=30) | Register::Zero) {
            return Err(CompileError::Register);
        }
        let native = self.read(Value::Register(address), 16)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, X(native));
        let word = match kind {
            CacheOp::CleanToPou => 0xd50b_7b20,
            CacheOp::CleanToPoc => 0xd50b_7a20,
            CacheOp::CleanInvalidateToPoc => 0xd50b_7e20,
            CacheOp::Zero => 0xd50b_7420,
            CacheOp::InvalidateInstruction => 0xd50b_7520,
        };
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code.push_u32(word | 16);
        let invalidate = kind == CacheOp::InvalidateInstruction;
        // IC 还欠运行时通知，中断须重试原指令；DC 已完成后直接接续。
        self.checkpoint(
            Pc::Guest(if invalidate {
                instruction.pc
            } else {
                instruction.next_pc()
            }),
            0,
            false,
        );
        if invalidate {
            self.exit(
                ExitKind::CacheInvalidate { address },
                Value::Immediate(instruction.next_pc()),
                instruction.length,
            )?;
        }
        Ok(())
    }

    pub(super) fn barrier(
        &mut self,
        instruction: &Instruction,
        kind: BarrierOp,
        option: u8,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 || option > 15 {
            return Err(CompileError::Unsupported("A64 barrier option"));
        }
        let word = match kind {
            BarrierOp::Dmb => 0xd503_30bf,
            BarrierOp::Dsb => 0xd503_309f,
            BarrierOp::Isb => 0xd503_30df,
        };
        self.code.push_u32(word | (u32::from(option) << 8));
        if kind == BarrierOp::Isb {
            self.exit(
                ExitKind::InstructionSync,
                Value::Immediate(instruction.next_pc()),
                instruction.length,
            )?;
        } else {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }
}
