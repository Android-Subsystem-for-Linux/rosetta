//! 内存ALU的读取与提交边界；整数计算继续使用共享x64发射器。
use super::*;
use crate::recovery::Location;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn memory_binary(
        &mut self,
        instruction: &Instruction,
        kind: Binary,
        destination: Option<BinaryDestination>,
        left: Operand,
        right: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let (address, other, memory_left) = match (left, right) {
            (Operand::Memory(address), Operand::Value(other)) => (address, other, true),
            (Operand::Value(other), Operand::Memory(address)) => (address, other, false),
            _ => {
                return Err(CompileError::Unsupported(
                    "memory ALU needs exactly one memory operand",
                ));
            }
        };
        let register = match destination {
            Some(BinaryDestination::Register(register)) => Some(register),
            Some(BinaryDestination::LeftMemory) if !memory_left => {
                return Err(CompileError::Register);
            }
            _ => None,
        };
        let store = destination == Some(BinaryDestination::LeftMemory);
        let Some(preserve) = self.memory_binary_load(instruction, address, other, width, store)?
        else {
            return Ok(());
        };
        let size = width.bits().trailing_zeros() - 3;
        let (a, b) = if memory_left { (24, 25) } else { (25, 24) };
        if store {
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        } else {
            // 真实读取已成功：只从捕获值完成ALU，不重读可被其他线程改变的内存。
            let completion = self.layout(Layout {
                complete_binary: Some(BinaryCompletion {
                    kind,
                    destination: register,
                    left: Location::Hardware(a),
                    right: Location::Hardware(b),
                    width,
                    flags: Flags::X64,
                }),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), completion, false);
        }
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.x64_binary(kind, register, a, b, width)?;
        if store {
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.code
                .push_u32(0x3900_0000 | (size << 30) | (23 << 5) | 21);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        if store {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        Ok(())
    }

    /// 成功后x23为映射地址、x24为一次真实读取值、x25为另一个输入。
    fn memory_binary_load(
        &mut self,
        instruction: &Instruction,
        address: Address,
        other: Value,
        width: Width,
        store: bool,
    ) -> Result<Option<u32>, CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let other = self.read(other, 25)?;
        if other != 25 {
            dynasm!(self.code; .arch aarch64; mov x25, X(other));
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(None);
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        if store && width != Width::Byte {
            self.x64_write_probe(instruction, width.bits() / 8, true);
        }
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        let size = width.bits().trailing_zeros() - 3;
        self.code
            .push_u32(0x3940_0000 | (size << 30) | (23 << 5) | 24);
        Ok(Some(preserve))
    }
}
