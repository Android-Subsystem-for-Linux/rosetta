//! MMX 的 x87 物理槽访问、64 位内存形式与冷提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::recovery::MmxCompletion;

impl Compiler {
    pub(in crate::backend) fn x64_mmx(
        &mut self,
        instruction: &Instruction,
        operation: MmxOperation,
    ) -> Result<(), CompileError> {
        self.mmx_pc = Some(instruction.pc);
        let result = self.mmx_operation(instruction, operation);
        self.mmx_pc = None;
        result
    }

    fn mmx_operation(
        &mut self,
        instruction: &Instruction,
        operation: MmxOperation,
    ) -> Result<(), CompileError> {
        match operation {
            MmxOperation::Load {
                destination,
                source,
                width,
            } => self.mmx_load(instruction, destination, source, width),
            MmxOperation::Store {
                destination,
                source,
                width,
            } => self.mmx_store(instruction, destination, source, width),
            MmxOperation::Move {
                destination,
                source,
            } => {
                self.mmx_load_registers(1 << source);
                self.vector_move(24 + destination, 24 + source, SimdWidth::Double)?;
                self.mmx_publish(instruction, Some(destination), false, Vec::new())
            }
            MmxOperation::Vector(operation) => self.mmx_vector(instruction, operation),
            MmxOperation::Empty => self.mmx_publish(instruction, None, true, Vec::new()),
        }
    }

    fn mmx_load(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let source = match source {
            Operand::Value(value) => {
                let register = self.read(value, 23)?;
                if width == Width::Word {
                    dynasm!(self.code; .arch aarch64; mov w23, W(register));
                    23
                } else {
                    register
                }
            }
            Operand::Memory(address) => {
                let bytes = width.bits() / 8;
                if !self.x64_memory_address(instruction, address, bytes)? {
                    return Ok(());
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                match width {
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w23, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x23, [x16]),
                    _ => return Err(CompileError::Unsupported("MMX load width")),
                }
                self.x64_read_barrier();
                23
            }
        };
        self.code
            .push_u32(0x9e67_0000 | (u32::from(source) << 5) | (24 + u32::from(destination)));
        self.mmx_publish(instruction, Some(destination), false, Vec::new())
    }

    fn mmx_store(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        match destination {
            Operand::Value(Value::Register(register)) => {
                self.load64(23, Frame::X87 + u32::from(source) * 16);
                self.write(
                    register,
                    23,
                    if width == Width::Double {
                        Width::Double
                    } else {
                        Width::Word
                    },
                )?;
                let bindings = vec![Binding {
                    register,
                    location: Location::Hardware(23),
                }];
                self.mmx_publish(instruction, None, false, bindings)
            }
            Operand::Memory(address) => {
                let bytes = width.bits() / 8;
                if !self.x64_memory_address(instruction, address, bytes)? {
                    return Ok(());
                }
                self.x64_write_probe(instruction, bytes, false);
                self.load64(23, Frame::X87 + u32::from(source) * 16);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                match width {
                    Width::Word => dynasm!(self.code; .arch aarch64; str w23, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; str x23, [x16]),
                    _ => return Err(CompileError::Unsupported("MMX store width")),
                }
                self.mmx_publish(instruction, None, false, Vec::new())
            }
            Operand::Value(Value::Immediate(_) | Value::GuestPc(_)) => {
                Err(CompileError::Unsupported("MMX immediate destination"))
            }
        }
    }

    fn mmx_vector(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
    ) -> Result<(), CompileError> {
        let destination = match operation {
            VectorOp::Shift { destination, .. }
            | VectorOp::Shuffle { destination, .. }
            | VectorOp::Binary { destination, .. }
            | VectorOp::Unary { destination, .. } => destination,
            _ => return Err(CompileError::Unsupported("MMX vector operation")),
        };
        let mut registers = 1 << destination;
        match operation {
            VectorOp::Shift {
                count: VectorCount::Source(VectorSource::Register(index)),
                ..
            } => registers |= 1 << index,
            VectorOp::Shuffle {
                source: VectorSource::Register(index),
                ..
            }
            | VectorOp::Unary {
                source: VectorSource::Register(index),
                ..
            } => registers |= 1 << index,
            VectorOp::Binary { left, right, .. } => {
                registers |= 1 << left;
                if let VectorSource::Register(index) = right {
                    registers |= 1 << index;
                }
            }
            _ => {}
        }
        self.mmx_load_registers(registers);
        let operation = self.mmx_map_operation(operation)?;
        if let VectorOp::Binary {
            kind: VectorBinary::Interleave { width, high: true },
            destination: mapped_destination,
            left,
            right,
        } = operation
        {
            let right = self.mmx_source_register(instruction, right)?;
            let Some(right) = right else {
                return Ok(());
            };
            for register in [left, right] {
                self.vector(
                    instruction,
                    VectorOp::Shift {
                        kind: VectorShift::Lanes {
                            kind: ShiftKind::Right,
                            width: Width::Double,
                        },
                        destination: register,
                        left: register,
                        count: VectorCount::Immediate(32),
                    },
                )?;
            }
            self.vector(
                instruction,
                VectorOp::Binary {
                    kind: VectorBinary::Interleave { width, high: false },
                    destination: mapped_destination,
                    left,
                    right: VectorSource::Register(right),
                },
            )?;
        } else if let VectorOp::Binary {
            kind: kind @ VectorBinary::Pack { .. },
            destination: mapped_destination,
            left,
            right,
        } = operation
        {
            let left = self.vector_index(left)? as u8;
            let right = self.mmx_source_register(instruction, right)?;
            let Some(right) = right else {
                return Ok(());
            };
            self.vector_move(23, left, SimdWidth::Quad)?;
            self.vector_insert(23, 1, right, 0, 3);
            self.vector(
                instruction,
                VectorOp::Binary {
                    kind,
                    destination: mapped_destination,
                    left: 23,
                    right: VectorSource::Register(23),
                },
            )?;
        } else {
            self.vector(instruction, operation)?;
        }
        self.mmx_publish(instruction, Some(destination), false, Vec::new())
    }

    fn mmx_source_register(
        &mut self,
        instruction: &Instruction,
        source: VectorSource,
    ) -> Result<Option<u8>, CompileError> {
        Ok(Some(match source {
            VectorSource::Register(index) => self.vector_index(index)? as u8,
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 8, aligned)? {
                    return Ok(None);
                }
                self.vector_load(instruction, SimdWidth::Double);
                self.x64_read_barrier();
                16
            }
        }))
    }

    fn mmx_map_operation(&self, operation: VectorOp) -> Result<VectorOp, CompileError> {
        fn register(index: u8) -> u8 {
            24 + index
        }
        fn map_source(source: VectorSource) -> VectorSource {
            match source {
                VectorSource::Register(index) => VectorSource::Register(register(index)),
                memory => memory,
            }
        }
        Ok(match operation {
            VectorOp::Shift {
                kind,
                destination,
                left,
                count,
            } => VectorOp::Shift {
                kind,
                destination: register(destination),
                left: register(left),
                count: match count {
                    VectorCount::Immediate(value) => VectorCount::Immediate(value),
                    VectorCount::Source(source) => VectorCount::Source(map_source(source)),
                    VectorCount::Lanes(source) => VectorCount::Lanes(map_source(source)),
                },
            },
            VectorOp::Shuffle {
                kind,
                destination,
                left,
                source,
                control,
            } => VectorOp::Shuffle {
                kind,
                destination: register(destination),
                left: register(left),
                source: map_source(source),
                control,
            },
            VectorOp::Binary {
                kind,
                destination,
                left,
                right,
            } => VectorOp::Binary {
                kind,
                destination: register(destination),
                left: register(left),
                right: map_source(right),
            },
            VectorOp::Unary {
                kind,
                destination,
                source,
            } => VectorOp::Unary {
                kind,
                destination: register(destination),
                source: map_source(source),
            },
            _ => return Err(CompileError::Unsupported("MMX vector mapping")),
        })
    }

    fn mmx_load_registers(&mut self, registers: u8) {
        for index in 0..8 {
            if registers & (1 << index) == 0 {
                continue;
            }
            let offset = Frame::X87 + index * 16;
            self.code
                .push_u32(0xfd40_0000 | ((offset / 8) << 10) | (28 << 5) | (24 + index));
        }
    }

    fn mmx_publish(
        &mut self,
        instruction: &Instruction,
        destination: Option<u8>,
        empty: bool,
        bindings: Vec<Binding>,
    ) -> Result<(), CompileError> {
        let saved_vectors = if let Some(destination) = destination {
            let offset = Frame::Q + 15 * 16;
            self.code
                .push_u32(0x3d80_0000 | ((offset / 16) << 10) | (28 << 5) | 15);
            self.vector_move(15, 24 + destination, SimdWidth::Quad)?;
            1 << 15
        } else {
            0
        };
        let layout = self.layout(Layout {
            bindings,
            saved_vectors,
            complete_mmx: Some(MmxCompletion { destination, empty }),
            ..Layout::default()
        });
        self.mmx_pc = None;
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        self.load64(23, Frame::X87_STATUS);
        if empty {
            self.constant(25, 0xffff_u64 << 32);
            dynasm!(self.code; .arch aarch64; orr x23, x23, x25);
        } else {
            self.constant(25, (0xffff_u64 << 32) | 0x3800_0000);
            dynasm!(self.code; .arch aarch64; bic x23, x23, x25);
        }
        self.store64(23, Frame::X87_STATUS);
        if let Some(destination) = destination {
            if destination >= 8 {
                return Err(CompileError::Register);
            }
            self.code.push_u32(0x9e66_0000 | (15 << 5) | 23);
            let offset = Frame::X87 + u32::from(destination) * 16;
            self.store64(23, offset);
            self.store64(31, offset + 8);
            let offset = Frame::Q + 15 * 16;
            self.code
                .push_u32(0x3dc0_0000 | ((offset / 16) << 10) | (28 << 5) | 15);
        }
        Ok(())
    }
}
