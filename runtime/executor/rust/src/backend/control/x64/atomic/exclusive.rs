//! 跨原生原子范围的单指令排他出口；不在生成码中等待其他执行者。
use super::*;

impl Compiler {
    pub(in crate::backend::control::x64) fn x64_atomic_begin_exclusive(
        &mut self,
        instruction: &Instruction,
        preserve: u32,
    ) -> Result<(), CompileError> {
        let serial = self.code.new_dynamic_label();
        self.load64(16, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr x16, [x16, NativeControl::ATOMIC_EXCLUSIVE]; cbnz x16, =>serial);
        // ADC/SBB/INC/DEC 已经捕获旧CF；退场必须还原完整的原延迟记录。
        let deferred = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64;
            ldp x19, x20, [x28, deferred]; ldp x21, x22, [x28, deferred + 16]);
        self.exit(
            ExitKind::AtomicBegin,
            Value::Immediate(instruction.pc),
            instruction.length,
        )?;
        self.code.dynamic_label(serial);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_atomic_complete(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        let parallel = self.code.new_dynamic_label();
        self.load64(16, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr x16, [x16, NativeControl::ATOMIC_EXCLUSIVE]; cbz x16, =>parallel);
        self.exit(
            ExitKind::AtomicComplete,
            Value::Immediate(instruction.next_pc_for(self.isa)),
            0,
        )?;
        self.code.dynamic_label(parallel);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
