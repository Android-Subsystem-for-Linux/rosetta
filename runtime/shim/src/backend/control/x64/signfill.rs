//! CWD/CDQ/CQO：把 RAX 的符号位填入 RDX，不改变 RAX 或 RFLAGS。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_sign_fill(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), CompileError> {
        let source = self.read(Value::Register(Register::Gpr(0)), 23)?;
        let one = 1u32;
        dynasm!(self.code; .arch aarch64; sbfx x23, X(source), u32::from(width.bits() - 1), one);
        self.x64_commit(instruction, &[(Register::Gpr(2), 23, width)])?;
        Ok(())
    }
}
