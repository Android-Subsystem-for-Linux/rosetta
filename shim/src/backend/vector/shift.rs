//! SSE移位：完整64位计数先限幅，保留NZCV和FPSR，不用饱和窄化修改QC。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::recovery::Location;
use dynasmrt::DynasmLabelApi;

impl Compiler {
    pub(super) fn vector_shift(
        &mut self,
        instruction: &Instruction,
        kind: VectorShift,
        destination: u8,
        left: u8,
        count: VectorCount,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "vector shift requires x64 scratch bank",
            ));
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        match count {
            VectorCount::Immediate(count) => {
                let layout = self.layout(Layout {
                    complete_vector: Some(Box::new(VectorCompletion::Shift {
                        kind,
                        destination,
                        left,
                        count: Location::Constant(u64::from(count)),
                    })),
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
                if left != destination {
                    self.vector_move(destination, left, SimdWidth::Quad)?;
                }
                self.vector_shift_immediate(kind, destination, count);
            }
            VectorCount::Source(count) => {
                let VectorShift::Lanes {
                    kind: direction,
                    width,
                } = kind
                else {
                    return Err(CompileError::Unsupported(
                        "byte shift requires an immediate",
                    ));
                };
                let memory = matches!(count, VectorSource::Memory { .. });
                let count = match count {
                    VectorSource::Register(index) => {
                        self.vector_index(index)?;
                        index
                    }
                    VectorSource::Memory { address, aligned } => {
                        let Some(access) = self.vector_access(instruction, address, 16, aligned)?
                        else {
                            return Ok(());
                        };
                        self.vector_load(instruction, SimdWidth::Quad, access);
                        16
                    }
                };
                let completion = VectorCompletion::Shift {
                    kind,
                    destination,
                    left,
                    count: Location::VectorLane {
                        vector: count,
                        lane: 0,
                    },
                };
                if memory {
                    self.vector_capture(instruction, completion);
                } else {
                    let layout = self.layout(Layout {
                        complete_vector: Some(Box::new(completion)),
                        ..Layout::default()
                    });
                    self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
                }
                self.vector_shift_register(direction, width, left, destination, count);
            }
            VectorCount::Lanes(count) => {
                self.vector_shift_lanes(instruction, kind, destination, left, count)?;
            }
        }
        Ok(())
    }

    fn vector_shift_lanes(
        &mut self,
        instruction: &Instruction,
        kind: VectorShift,
        destination: u8,
        left: u8,
        count: VectorSource,
    ) -> Result<(), CompileError> {
        let VectorShift::Lanes {
            kind: direction,
            width,
        } = kind
        else {
            return Err(CompileError::Unsupported(
                "byte shift requires an immediate",
            ));
        };
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("per-lane vector shift width"));
        }
        let memory = matches!(count, VectorSource::Memory { .. });
        let count = match count {
            VectorSource::Register(index) => {
                self.vector_index(index)?;
                index
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                16
            }
        };
        let completion = VectorCompletion::ShiftLanes {
            kind,
            destination,
            left,
            count,
        };
        if memory {
            self.vector_capture(instruction, completion);
        } else {
            let layout = self.layout(Layout {
                complete_vector: Some(Box::new(completion)),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        }
        self.vector_move(17, count, SimdWidth::Quad)?;
        let limit = u32::from(if direction == ShiftKind::Arithmetic {
            width.bits() - 1
        } else {
            width.bits()
        });
        dynasm!(self.code; .arch aarch64; movi V(18).S4, limit);
        if width == Width::Double {
            dynasm!(self.code
                ; .arch aarch64
                ; uqxtn V(17).S2, V(17).D2
                ; umin V(17).S2, V(17).S2, V(18).S2
                ; uxtl V(17).D2, V(17).S2
            );
        } else {
            dynasm!(self.code
                ; .arch aarch64
                ; umin V(17).S4, V(17).S4, V(18).S4
            );
        }
        if direction != ShiftKind::Left {
            if width == Width::Double {
                dynasm!(self.code; .arch aarch64; neg V(17).D2, V(17).D2);
            } else {
                dynasm!(self.code; .arch aarch64; neg V(17).S4, V(17).S4);
            }
        }
        if width == Width::Double {
            if direction == ShiftKind::Arithmetic {
                return Err(CompileError::Unsupported("64-bit arithmetic vector shift"));
            }
            dynasm!(self.code
                ; .arch aarch64
                ; ushl V(destination).D2, V(left).D2, V(17).D2
            );
        } else if direction == ShiftKind::Arithmetic {
            dynasm!(self.code
                ; .arch aarch64
                ; sshl V(destination).S4, V(left).S4, V(17).S4
            );
        } else {
            dynasm!(self.code
                ; .arch aarch64
                ; ushl V(destination).S4, V(left).S4, V(17).S4
            );
        }
        Ok(())
    }

    fn vector_shift_register(
        &mut self,
        kind: ShiftKind,
        width: Width,
        source: u8,
        destination: u8,
        count: u8,
    ) {
        let bits = u32::from(width.bits());
        self.code
            .push_u32(0x4e08_3c00 | (u32::from(count) << 5) | 16);
        self.code
            .push_u32(0xd340_0000 | (bits.trailing_zeros() << 16) | (63 << 10) | (16 << 5) | 17);
        let ready = self.code.new_dynamic_label();
        self.zero_condition(17, true, false, ready);
        self.constant(
            16,
            u64::from(if kind == ShiftKind::Arithmetic {
                bits - 1
            } else {
                bits
            }),
        );
        self.code.dynamic_label(ready);
        if kind != ShiftKind::Left {
            self.code.push_u32(0x4b10_03f0);
        }
        self.code.push_u32(0x4e01_0e11); // DUP V17.16B,W16；USHL/SSHL读取各lane的低8位。
        let word = if kind == ShiftKind::Arithmetic {
            0x4e20_4400
        } else {
            0x6e20_4400
        };
        let size = bits.trailing_zeros() - 3;
        self.code.push_u32(
            word | (size << 22) | (17 << 16) | (u32::from(source) << 5) | u32::from(destination),
        );
    }

    fn vector_shift_immediate(&mut self, kind: VectorShift, destination: u8, count: u8) {
        if count == 0 {
            return;
        }
        let destination = u32::from(destination);
        let (direction, width) = match kind {
            VectorShift::Lanes { kind, width } => (kind, width),
            VectorShift::Bytes { left } => {
                if count >= 16 {
                    self.vector_zero(destination);
                } else {
                    self.vector_zero(16);
                    let (a, b, offset) = if left {
                        (16, destination, 16 - count)
                    } else {
                        (destination, 16, count)
                    };
                    self.code.push_u32(
                        0x6e00_0000
                            | (b << 16)
                            | (u32::from(offset) << 11)
                            | (a << 5)
                            | destination,
                    );
                }
                return;
            }
        };
        let bits = u32::from(width.bits());
        let count = u32::from(count);
        if count >= bits && direction != ShiftKind::Arithmetic {
            self.vector_zero(destination);
            return;
        }
        let count = count.min(bits - 1);
        let (word, immediate) = match direction {
            ShiftKind::Left => (0x4f00_5400, bits + count),
            ShiftKind::Right => (0x6f00_0400, 2 * bits - count),
            ShiftKind::Arithmetic => (0x4f00_0400, 2 * bits - count),
        };
        self.code
            .push_u32(word | (immediate << 16) | (destination << 5) | destination);
    }

    pub(in crate::backend) fn vector_zero(&mut self, destination: u32) {
        self.code
            .push_u32(0x6e20_1c00 | (destination << 16) | (destination << 5) | destination);
    }
}
