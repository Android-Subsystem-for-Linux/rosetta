//! FST/FSTP 的寄存器与浮点内存存储。
use super::*;

impl Compiler {
    pub(super) fn x87_store(
        &mut self,
        instruction: &Instruction,
        destination: X87Destination,
        pop: bool,
    ) -> Result<(), CompileError> {
        if let X87Destination::Memory { address, width } = destination {
            let bytes = match width {
                X87Width::Single => 4,
                X87Width::Double => 8,
                X87Width::Extended => 10,
            };
            if !self.x64_memory_address(instruction, address, bytes)? {
                return Ok(());
            }
            dynasm!(self.code; .arch aarch64; fmov d16, x16);
            if width != X87Width::Extended {
                self.x87_read_stack(0);
                self.x87_narrow_value(width);
                self.x87_apply_exceptions(instruction);
                return self.x87_store_narrow(instruction, width, pop);
            }
        }
        self.x87_read_stack(0);
        self.x87_apply_exceptions(instruction);
        match destination {
            X87Destination::Stack(index) => {
                self.x87_write_stack(instruction, index, pop);
                Ok(())
            }
            X87Destination::Memory {
                width: X87Width::Extended,
                ..
            } => {
                dynasm!(self.code; .arch aarch64;
                    fmov d17, x17;
                    fmov d18, x18;
                    fmov x16, d16
                );
                self.x64_write_probe(instruction, 10, false);
                dynasm!(self.code; .arch aarch64;
                    fmov x16, d16;
                    fmov x17, d17;
                    fmov x18, d18;
                    dmb ish
                );
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                dynasm!(self.code; .arch aarch64; str x17, [x16]; strh w18, [x16, 8]);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                if pop {
                    self.x87_pop(instruction);
                } else {
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
                Ok(())
            }
            _ => unreachable!("narrow store returned above"),
        }
    }
}
