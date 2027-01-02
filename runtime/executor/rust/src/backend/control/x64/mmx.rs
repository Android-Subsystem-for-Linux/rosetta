//! MMX 的 x87 物理槽访问、64 位内存形式与冷提交。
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
            MmxOperation::MaskByteStore {
                source,
                mask,
                address,
            } => self.mmx_mask_byte_store(instruction, source, mask, address),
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
                if !matches!(width, Width::Word | Width::Double) {
                    return Err(CompileError::Unsupported("MMX load width"));
                }
                let bytes = width.bits() / 8;
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                        return Ok(());
                    }
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        23,
                        0,
                        Pc::Guest(instruction.pc),
                        0,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, bytes)? {
                        return Ok(());
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_x64_load(instruction.pc, width, 23, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                }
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
                if !matches!(width, Width::Word | Width::Double) {
                    return Err(CompileError::Unsupported("MMX store width"));
                }
                let bytes = width.bits() / 8;
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                        return Ok(());
                    }
                    self.load64(23, Frame::X87 + u32::from(source) * 16);
                    let publish_layout = self.layout(Layout {
                        complete_mmx: Some(MmxCompletion {
                            destination: None,
                            empty: false,
                        }),
                        ..Layout::default()
                    });
                    // 跨 4 KiB 写成功后已进入 `mmx_publish` 阶段（`mmx_pc = None`）。
                    let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
                    let saved_mmx_pc = self.mmx_pc.take();
                    let resume_point =
                        self.make_point(Pc::Guest(instruction.next_pc()), publish_layout, false);
                    self.mmx_pc = saved_mmx_pc;
                    let cross = self.code.new_dynamic_label();
                    let done = self.code.new_dynamic_label();
                    let desc = crate::soft_mmu::SoftMmuCrossDesc::encode_normal(
                        crate::soft_mmu::SoftMmuNormalDesc {
                            op: crate::soft_mmu::SoftMmuOp::GprStore,
                            size_log2: bytes.trailing_zeros() as u8,
                            ext: crate::soft_mmu::SoftMmuExt::Zero64,
                            wb_is_pre: false,
                            wb_wrap32: false,
                            target0: crate::soft_mmu::TargetSlot::HwGpr(23),
                            target1: crate::soft_mmu::TargetSlot::None,
                            wb_target: crate::soft_mmu::TargetSlot::None,
                            wb_delta: 0,
                        },
                    );
                    self.queue_soft_mmu_cross(crate::backend::memory::SoftMmuCrossStub {
                        label: cross,
                        fault_point,
                        resume_point,
                        resume_label: done,
                        desc,
                        slow_brk: crate::soft_mmu::SOFT_MMU_BRK_SLOW_WRITE,
                        prepare: crate::backend::memory::CrossPrepare::None,
                        reload_x16: false,
                    });
                    self.emit_soft_mmu_translate(
                        bytes,
                        crate::backend::memory::SoftMmuAccess::Write,
                        Some(cross),
                        fault_point,
                        false,
                    );
                    self.restore_point(fault_point);
                    self.emit_store(width, 23, 16);
                    self.code.dynamic_label(done);
                    self.restore_point(resume_point);
                    return self.mmx_publish(instruction, None, false, Vec::new());
                }
                if !self.x64_memory_address(instruction, address, bytes)? {
                    return Ok(());
                }
                self.load64(23, Frame::X87 + u32::from(source) * 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_x64_store(instruction.pc, width, 23, 16);
                self.mmx_publish(instruction, None, false, Vec::new())
            }
            Operand::Value(Value::Immediate(_) | Value::GuestPc(_)) => {
                Err(CompileError::Unsupported("MMX immediate destination"))
            }
        }
    }

    /// `MASKMOVQ`：按 `mask` 每字节最高位（bit 7）选择性写 `[rDI + lane]`，屏蔽字节不访存、
    /// 不触发缺页（全零掩码即使 `[rDI]` 未映射也不故障），随后完成 MMX 状态转换（`FTW=0, TOP=0`）。
    fn mmx_mask_byte_store(
        &mut self,
        instruction: &Instruction,
        source: u8,
        mask: u8,
        address: Address,
    ) -> Result<(), CompileError> {
        if source >= 8 || mask >= 8 {
            return Err(CompileError::Register);
        }
        self.mmx_load_registers((1 << source) | (1 << mask));
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        for lane in 0u8..8 {
            // UMOV W17, V(24 + mask).B[lane]
            self.code
                .push_u32(0x0e01_3c00 | (u32::from(lane) << 17) | (u32::from(24 + mask) << 5) | 17);
            let skip = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64; tbz w17, 7, =>skip);
            let mut lane_address = address;
            lane_address.displacement = lane_address.displacement.wrapping_add(i64::from(lane));
            if self.is_soft_mmu(instruction.pc) {
                if !self.x64_guest_address(instruction, lane_address, 1)? {
                    self.code.dynamic_label(skip);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                    continue;
                }
                // UMOV W23, V(24 + source).B[lane]
                self.code.push_u32(
                    0x0e01_3c00 | (u32::from(lane) << 17) | (u32::from(24 + source) << 5) | 23,
                );
                self.x64_soft_mmu_store_ea(
                    instruction,
                    Width::Byte,
                    23,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                );
            } else {
                if !self.x64_memory_address(instruction, lane_address, 1)? {
                    self.code.dynamic_label(skip);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                    continue;
                }
                // UMOV W23, V(24 + source).B[lane]
                self.code.push_u32(
                    0x0e01_3c00 | (u32::from(lane) << 17) | (u32::from(24 + source) << 5) | 23,
                );
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_x64_store(instruction.pc, Width::Byte, 23, 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            }
            self.code.dynamic_label(skip);
        }
        self.mmx_publish(instruction, None, false, Vec::new())
    }

    fn mmx_vector(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
    ) -> Result<(), CompileError> {
        let (VectorOp::Shift { destination, .. }
        | VectorOp::Shuffle { destination, .. }
        | VectorOp::Binary { destination, .. }
        | VectorOp::Unary { destination, .. }) = operation
        else {
            return Err(CompileError::Unsupported("MMX vector operation"));
        };
        let mut registers = 1 << destination;
        match operation {
            VectorOp::Shift {
                count: VectorCount::Source(VectorSource::Register(index)),
                ..
            }
            | VectorOp::Shuffle {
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
        let operation = Self::mmx_map_operation(operation)?;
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
                let Some(access) = self.vector_access(instruction, address, 8, aligned)? else {
                    return Ok(None);
                };
                self.vector_load(instruction, SimdWidth::Double, access);
                16
            }
        }))
    }

    fn mmx_map_operation(operation: VectorOp) -> Result<VectorOp, CompileError> {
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
            self.constant(23, 0xffff);
            self.store64(23, offset + 8);
            let offset = Frame::Q + 15 * 16;
            self.code
                .push_u32(0x3dc0_0000 | ((offset / 16) << 10) | (28 << 5) | 15);
        }
        Ok(())
    }
}
