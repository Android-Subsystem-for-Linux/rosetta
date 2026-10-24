//! CLD/STD：只提交 RFLAGS.DF，保留其它状态和延迟算术记录。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_direction_flag(
        &mut self,
        instruction: &Instruction,
        set: bool,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.load64(16, Frame::FLAGS);
        self.constant(17, 0x400);
        if set {
            dynasm!(self.code; .arch aarch64; orr x16, x16, x17);
        } else {
            dynasm!(self.code; .arch aarch64; bic x16, x16, x17);
        }
        self.store64(16, Frame::FLAGS);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
