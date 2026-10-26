//! SSE移位：完整64位计数先限幅，保留NZCV和FPSR，不用饱和窄化修改QC。
use super::*;
use crate::recovery::Location;
use dynasmrt::DynasmLabelApi;

impl Compiler {
    pub(super) fn vector_shift(
        &mut self,
        instruction: &Instruction,
        kind: VectorShift,
        destination: u8,
        count: VectorCount,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "vector shift requires x64 scratch bank",
            ));
        }
        self.vector_index(destination)?;
        match count {
            VectorCount::Immediate(count) => {
                let layout = self.layout(Layout {
                    complete_vector: Some(VectorCompletion::Shift {
                        kind,
                        destination,
                        count: Location::Constant(u64::from(count)),
                    }),
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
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
                        if !self.vector_address(instruction, address, 16, aligned)? {
                            return Ok(());
                        }
                        self.vector_load(instruction, SimdWidth::Quad);
                        16
                    }
                };
                let completion = VectorCompletion::Shift {
                    kind,
                    destination,
                    count: Location::VectorLane {
                        vector: count,
                        lane: 0,
                    },
                };
                if memory {
                    self.vector_capture(instruction, completion);
                } else {
                    let layout = self.layout(Layout {
                        complete_vector: Some(completion),
                        ..Layout::default()
                    });
                    self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
                }
                self.vector_shift_register(direction, width, destination, count);
            }
        }
        Ok(())
    }

    fn vector_shift_register(&mut self, kind: ShiftKind, width: Width, destination: u8, count: u8) {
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
            word | (size << 22)
                | (17 << 16)
                | (u32::from(destination) << 5)
                | u32::from(destination),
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

    fn vector_zero(&mut self, destination: u32) {
        self.code
            .push_u32(0x6e20_1c00 | (destination << 16) | (destination << 5) | destination);
    }
}
