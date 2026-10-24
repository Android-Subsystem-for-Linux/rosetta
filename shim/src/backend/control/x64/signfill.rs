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
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(2),
                location: Location::Frame(Register::Gpr(2)),
            }],
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.write(Register::Gpr(2), 23, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
