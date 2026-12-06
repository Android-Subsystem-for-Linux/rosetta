//! FCHS/FABS 的 ST0 符号操作与 FXCH 栈交换。
use super::*;

impl Compiler {
    pub(super) fn x87_sign(
        &mut self,
        instruction: &Instruction,
        absolute: bool,
    ) -> Result<(), CompileError> {
        self.x87_read_stack(0);
        self.x87_apply_exceptions(instruction);
        if absolute {
            dynasm!(self.code; .arch aarch64; and x18, x18, 0x7fff);
        } else {
            self.constant(25, 0x8000);
            dynasm!(self.code; .arch aarch64; eor x18, x18, x25);
        }
        self.x87_write_stack(instruction, 0, false);
        Ok(())
    }

    pub(super) fn x87_exchange(
        &mut self,
        instruction: &Instruction,
        other: u8,
    ) -> Result<(), CompileError> {
        self.x87_read_stack(0);
        dynasm!(self.code; .arch aarch64;
            fmov d16, x17;
            fmov d17, x18;
            fmov d18, x26;
            fmov d20, x24
        );
        self.x87_read_stack(other);
        dynasm!(self.code; .arch aarch64;
            fmov x25, d20;
            orr x24, x24, x25;
            fmov d19, x17;
            fmov d21, x18;
            fmov d22, x26
        );
        self.x87_apply_exceptions(instruction);
        self.load64(23, Frame::X87_STATUS);
        dynasm!(self.code; .arch aarch64;
            ubfx x16, x23, 27, 3;
            fmov d23, x16;
            fmov x17, d19;
            fmov x18, d21;
            fmov x26, d22
        );
        self.x87_set_tag();
        self.x87_write_data();
        dynasm!(self.code; .arch aarch64;
            fmov x16, d23;
            add x16, x16, u32::from(other);
            and x16, x16, 7;
            fmov x17, d16;
            fmov x18, d17;
            fmov x26, d18
        );
        self.x87_set_tag();
        self.x87_write_data();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
