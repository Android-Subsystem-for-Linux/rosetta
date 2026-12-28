//! 内存ALU的读取与提交边界；整数计算继续使用共享x64发射器。
use super::*;
use crate::recovery::Location;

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
        if !store {
            return self.memory_binary_source(
                instruction,
                kind,
                register,
                address,
                other,
                width,
                memory_left,
            );
        }
        if self.x64_flags_dead {
            return self.memory_binary_dead(instruction, kind, address, other, width);
        }
        let Some(preserve) = self.memory_binary_load(instruction, address, other, width)? else {
            return Ok(());
        };
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_binary(kind, None, 19, 20, width)?;
        if self.is_soft_mmu(instruction.pc) {
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_soft_mmu_store_ea(
                instruction,
                width,
                21,
                preserve,
                Pc::Guest(instruction.next_pc()),
                0,
            );
            return Ok(());
        }
        let size = width.bits().trailing_zeros() - 3;
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.code
            .push_u32(0x3900_0000 | (size << 30) | (23 << 5) | 21);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    /// 内存只作源操作数：读入 x24 之前不改写 x19–x22，故障时延迟记录仍在寄存器中，
    /// 不需要先发布到 Frame.deferred。读取成功后只从捕获值完成 ALU，不重读可被其他
    /// 线程改变的内存。
    fn memory_binary_source(
        &mut self,
        instruction: &Instruction,
        kind: Binary,
        destination: Option<Register>,
        address: Address,
        other: Value,
        width: Width,
        memory_left: bool,
    ) -> Result<(), CompileError> {
        if self.x64_constant_fault(instruction, address, u16::from(width.bits() / 8))? {
            return Ok(());
        }
        self.x64_load_source(instruction, address, width, 24)?;
        let other = match other {
            Value::Immediate(value) => Location::Constant(value),
            other => match self.read(other, 25)? {
                31 => Location::Constant(0),
                register => Location::Hardware(register),
            },
        };
        let memory = Location::Hardware(24);
        let (left, right) = if memory_left {
            (memory, other)
        } else {
            (other, memory)
        };
        let completion = |left, right| Layout {
            complete_binary: Some(Box::new(BinaryCompletion {
                kind,
                destination,
                left,
                right,
                width,
                flags: Flags::X64,
            })),
            ..Layout::default()
        };
        let captured = self.layout(completion(left, right));
        self.checkpoint(Pc::Guest(instruction.next_pc()), captured, false);
        if self.x64_flags_dead {
            // 读取已成功；标志已死，只用捕获值提交目的，不改延迟记录。
            let mut operand = |location| match location {
                Location::Hardware(register) => register,
                Location::Constant(value) => {
                    self.constant(25, value);
                    25
                }
                _ => unreachable!("memory ALU operand location"),
            };
            let (left, right) = (operand(left), operand(right));
            self.x64_binary_dead(kind, destination, left, right, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            return Ok(());
        }
        for (target, location) in [(19, left), (20, right)] {
            match location {
                Location::Hardware(source) => {
                    dynasm!(self.code; .arch aarch64; mov X(target), X(source));
                }
                Location::Constant(value) => self.constant(target, value),
                _ => unreachable!("memory ALU operand location"),
            }
        }
        let moved = self.layout(completion(Location::Hardware(19), Location::Hardware(20)));
        self.checkpoint(Pc::Guest(instruction.next_pc()), moved, false);
        self.x64_binary(kind, destination, 19, 20, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    /// 标志已死的读改写：延迟记录留在 x19–x22 不动，读入 x24 运算后写回。写入是提交点，
    /// 之前被打断时整条重做；跨页写入照常先探测两页的写权限。
    fn memory_binary_dead(
        &mut self,
        instruction: &Instruction,
        kind: Binary,
        address: Address,
        other: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let other = self.read(other, 25)?;
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(());
            }
            dynasm!(self.code; .arch aarch64; mov x23, x16);
            self.x64_soft_mmu_load_ea(instruction, width, 24, 0, Pc::Guest(instruction.pc), 0);
            self.code.push_u32(
                Self::x64_binary_opcode(kind, width == Width::Double)
                    | (u32::from(other) << 16)
                    | (24 << 5)
                    | 24,
            );
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_soft_mmu_store_ea(
                instruction,
                width,
                24,
                0,
                Pc::Guest(instruction.next_pc()),
                0,
            );
            return Ok(());
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        if width != Width::Byte {
            self.x64_write_probe(instruction, width.bits() / 8, false);
        }
        let size = width.bits().trailing_zeros() - 3;
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code
            .push_u32(0x3940_0000 | (size << 30) | (23 << 5) | 24);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.code.push_u32(
            Self::x64_binary_opcode(kind, width == Width::Double)
                | (u32::from(other) << 16)
                | (24 << 5)
                | 24,
        );
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code
            .push_u32(0x3900_0000 | (size << 30) | (23 << 5) | 24);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    /// 读改写：成功后 x23 为映射地址（Soft-MMU 下为 guest_ea），x19 为读出的左值、x20 为右值。
    /// x19/x20 在读取之前已改写，未提交的恢复点从 Frame.deferred 取原记录。
    fn memory_binary_load(
        &mut self,
        instruction: &Instruction,
        address: Address,
        other: Value,
        width: Width,
    ) -> Result<Option<u32>, CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let other = self.read(other, 20)?;
        if other != 20 {
            dynasm!(self.code; .arch aarch64; mov x20, X(other));
        }
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(None);
            }
            dynasm!(self.code; .arch aarch64; mov x23, x16);
            self.x64_soft_mmu_load_ea(
                instruction,
                width,
                19,
                preserve,
                Pc::Guest(instruction.pc),
                preserve,
            );
            return Ok(Some(preserve));
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(None);
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        if width != Width::Byte {
            self.x64_write_probe(instruction, width.bits() / 8, true);
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        let size = width.bits().trailing_zeros() - 3;
        self.code
            .push_u32(0x3940_0000 | (size << 30) | (23 << 5) | 19);
        Ok(Some(preserve))
    }
}
