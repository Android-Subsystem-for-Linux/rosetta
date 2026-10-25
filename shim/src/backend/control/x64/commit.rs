//! x64 寄存器结果的前滚提交。结果与新延迟记录都已就绪后才逐个写目的；
//! 中途恢复视为本指令已完成，未写的目的从结果寄存器读取，不读入口 Frame。
use super::*;

impl Compiler {
    pub(super) fn x64_commit(
        &mut self,
        instruction: &Instruction,
        writes: &[(Register, u8, Width)],
    ) -> Result<(), CompileError> {
        let bindings = writes
            .iter()
            .map(|&(register, hardware, width)| Self::x64_result_binding(register, hardware, width))
            .collect::<Result<Vec<_>, _>>()?;
        for (index, &(register, hardware, width)) in writes.iter().enumerate() {
            self.memory_checkpoint(instruction, &bindings[index..]);
            self.write(register, hardware, width)?;
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(super) fn x64_register_parts(register: Register) -> Result<(u8, u32), CompileError> {
        match register {
            Register::Gpr(index) if index < 16 => Ok((index, 0)),
            Register::HighByte(index) if index < 4 => Ok((index, 8)),
            _ => Err(CompileError::Register),
        }
    }

    /// 把 hardware 中的结果按 x64 写入规则绑定到目的：8/16 位保留其余位，32 位零扩展。
    pub(super) fn x64_result_binding(
        register: Register,
        hardware: u8,
        width: Width,
    ) -> Result<Binding, CompileError> {
        let (original, shift) = Self::x64_register_parts(register)?;
        let location = match (width, shift) {
            (Width::Byte | Width::Half | Width::Word, 0) | (Width::Byte, 8) => Location::Partial {
                hardware,
                original,
                shift: shift as u8,
                width,
            },
            (Width::Double, 0) => Location::Hardware(hardware),
            _ => return Err(CompileError::Register),
        };
        Ok(Binding {
            register: Register::Gpr(original),
            location,
        })
    }
}
