//! 地址型 cache 指令保持真实访问效果。IC IVAU 只记入 Frame，到完成它的 DSB
//! 才一次交给运行时撤销；ISB 仍是交付运行时的同步边界。

use super::{CompileError, Compiler, memory::SoftMmuAccess};
use crate::{ir::*, recovery::Pc, source::Isa, state::Frame};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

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
        let word = match kind {
            CacheOp::CleanToPou => 0xd50b_7b20,
            CacheOp::CleanToPoc => 0xd50b_7a20,
            CacheOp::CleanInvalidateToPoc => 0xd50b_7e20,
            CacheOp::Zero => 0xd50b_7420,
            CacheOp::InvalidateInstruction => 0xd50b_7520,
        };
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        if soft_mmu {
            if native != 16 {
                dynasm!(self.code; .arch aarch64; mov x16, X(native));
            }
            let access = match kind {
                CacheOp::CleanToPou | CacheOp::CleanToPoc | CacheOp::InvalidateInstruction => {
                    SoftMmuAccess::CacheRead
                }
                CacheOp::CleanInvalidateToPoc => SoftMmuAccess::CacheWrite,
                CacheOp::Zero => SoftMmuAccess::Write,
            };
            let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
            self.emit_soft_mmu_translate(1, access, None, fault_point, false);
            self.restore_point(fault_point);
        } else {
            dynasm!(self.code; .arch aarch64; add x16, x27, X(native));
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        }
        self.code.push_u32(word | 16);
        if kind != CacheOp::InvalidateInstruction {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            return Ok(());
        }
        // 记录完成前被打断时重试原 IC；重复记录同一行无害。
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.record_invalidation(instruction, address, soft_mmu)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    /// 暂存区满时退场取空后重试本条 IC。Soft-MMU 模式下必须重读原始 guest EA
    /// （绝不对可能来自 `AliasPool` 的 `x16` 做 `sub x16, x16, x27`）。
    fn record_invalidation(
        &mut self,
        instruction: &Instruction,
        address: Register,
        soft_mmu: bool,
    ) -> Result<(), CompileError> {
        let count = Frame::IC_COUNT;
        let lines = Frame::IC_LINES_OFFSET;
        let full_bit = Frame::IC_LINES.trailing_zeros();
        let full = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            ldr x17, [x28, count];
            tbnz x17, full_bit, =>full
        );
        let guest_ea = if soft_mmu {
            self.read(Value::Register(address), 16)?
        } else {
            dynasm!(self.code; .arch aarch64; sub x16, x16, x27);
            16
        };
        dynasm!(self.code; .arch aarch64;
            add x17, x28, x17, lsl 3;
            str X(guest_ea), [x17, lines];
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

    /// x64 `CLFLUSH`/`CLFLUSHOPT`：使用只需读权限的 `DC CVAU` 加 `DSB ISH`，不触发只读页故障。
    pub(super) fn x64_clflush(
        &mut self,
        instruction: &Instruction,
        address: Address,
    ) -> Result<(), CompileError> {
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, 1)? {
                return Ok(());
            }
            let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
            self.emit_soft_mmu_translate(1, SoftMmuAccess::CacheRead, None, fault_point, false);
            self.restore_point(fault_point);
        } else {
            if !self.x64_memory_address(instruction, address, 1)? {
                return Ok(());
            }
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        }
        self.code.push_u32(0xd50b_7b20 | 16); // DC CVAU, x16
        self.code.push_u32(0xd503_3b9f); // DSB ISH
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(super) fn barrier(
        &mut self,
        instruction: &Instruction,
        kind: BarrierOp,
        option: u8,
    ) -> Result<(), CompileError> {
        if option > 15 {
            return Err(CompileError::Unsupported("barrier option"));
        }
        let word = match kind {
            BarrierOp::Dmb => 0xd503_30bf,
            BarrierOp::Dsb => 0xd503_309f,
            BarrierOp::Isb => 0xd503_30df,
        };
        self.code.push_u32(word | (u32::from(option) << 8));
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
