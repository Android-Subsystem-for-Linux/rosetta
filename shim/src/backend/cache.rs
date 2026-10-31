//! 地址型 cache 指令保持真实访问效果。IC IVAU 只记入 Frame，到完成它的 DSB
//! 才一次交给运行时撤销；ISB 仍是交付运行时的同步边界。

use super::{CompileError, Compiler};
use crate::{ir::*, recovery::Pc, source::Isa, state::Frame};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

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
        if kind != CacheOp::InvalidateInstruction {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            return Ok(());
        }
        // 记录完成前被打断时重试原 IC；重复记录同一行无害。
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.record_invalidation(instruction)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    /// x16 是刚维护的宿主地址。暂存区满时退场取空后重试本条 IC。
    fn record_invalidation(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        let count = Frame::IC_COUNT;
        let lines = Frame::IC_LINES_OFFSET;
        let full_bit = Frame::IC_LINES.trailing_zeros();
        let full = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            ldr x17, [x28, count];
            tbnz x17, full_bit, =>full;
            sub x16, x16, x27;
            add x17, x28, x17, lsl 3;
            str x16, [x17, lines];
            ldr x16, [x28, count];
            add x16, x16, 1;
            str x16, [x28, count];
            b =>done;
            =>full);
        self.exit(
            ExitKind::CacheSync,
            Value::Immediate(instruction.pc),
            instruction.length,
        )?;
        self.code.dynamic_label(done);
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
            return Ok(());
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        if kind == BarrierOp::Dsb {
            // DSB 完成此前的 IC；只有确有暂存行时才退场，无标志位比较。
            let count = Frame::IC_COUNT;
            let skip = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64; ldr x17, [x28, count]; cbz x17, =>skip);
            self.exit(
                ExitKind::CacheSync,
                Value::Immediate(instruction.next_pc()),
                instruction.length,
            )?;
            self.code.dynamic_label(skip);
        }
        Ok(())
    }
}
