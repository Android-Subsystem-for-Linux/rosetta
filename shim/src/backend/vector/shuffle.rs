//! SSE立即数重排：编译期选择广播/交换或DUP/INS，原输入保持到可恢复的提交点。
use super::*;

impl Compiler {
    pub(super) fn vector_shuffle(
        &mut self,
        instruction: &Instruction,
        kind: VectorShuffle,
        destination: u8,
        source: VectorSource,
        control: u8,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "vector shuffle requires x64 scratch bank",
            ));
        }
        self.vector_index(destination)?;
        if matches!(
            kind,
            VectorShuffle::PackedSingles | VectorShuffle::PackedDoubles
        ) {
            return self.packed_shuffle(instruction, kind, destination, source, control);
        }
        let memory = matches!(source, VectorSource::Memory { .. });
        let source = match source {
            VectorSource::Register(source) => {
                self.vector_index(source)?;
                source
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                16
            }
        };
        let completion = VectorCompletion::Shuffle {
            kind,
            destination,
            left: source,
            source,
            control,
        };
        if memory {
            self.vector_capture(instruction, completion);
        } else {
            self.shuffle_checkpoint(instruction, completion);
        }
        if control == 0xe4 {
            return self.vector_move(destination, source, SimdWidth::Quad);
        }
        if kind == VectorShuffle::Dwords {
            self.shuffle_dwords(destination, source, control)?;
        } else {
            self.shuffle_words(instruction, kind, destination, source, control)?;
        }
        Ok(())
    }

    fn packed_shuffle(
        &mut self,
        instruction: &Instruction,
        kind: VectorShuffle,
        destination: u8,
        source: VectorSource,
        control: u8,
    ) -> Result<(), CompileError> {
        self.vector_move(17, destination, SimdWidth::Quad)?;
        let memory = matches!(source, VectorSource::Memory { .. });
        let source = match source {
            VectorSource::Register(source) => {
                self.vector_index(source)?;
                if source == destination { 17 } else { source }
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                16
            }
        };
        let completion = VectorCompletion::Shuffle {
            kind,
            destination,
            left: 17,
            source,
            control,
        };
        if memory {
            self.vector_capture(instruction, completion);
        } else {
            self.shuffle_checkpoint(instruction, completion);
        }
        let (lanes, bits, size) = if kind == VectorShuffle::PackedSingles {
            (4, 2, 2)
        } else {
            (2, 1, 3)
        };
        for lane in 0..lanes {
            let input = if lane < lanes / 2 { 17 } else { source };
            let from = (control >> (lane * bits)) & ((1 << bits) - 1);
            self.vector_insert(destination, lane, input, from, size);
        }
        Ok(())
    }

    fn shuffle_checkpoint(&mut self, instruction: &Instruction, completion: VectorCompletion) {
        let layout = self.layout(Layout {
            complete_vector: Some(completion),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
    }

    fn shuffle_dwords(
        &mut self,
        destination: u8,
        source: u8,
        control: u8,
    ) -> Result<(), CompileError> {
        let (d, s) = (u32::from(destination), u32::from(source));
        match control {
            0xb1 => self.code.push_u32(0x4ea0_0800 | (s << 5) | d),
            0x4e => self.code.push_u32(0x6e00_4000 | (s << 16) | (s << 5) | d),
            0x00 | 0x55 | 0xaa | 0xff => {
                let lane = u32::from(control & 3);
                self.code
                    .push_u32(0x4e00_0400 | ((4 | (lane << 3)) << 16) | (s << 5) | d);
            }
            _ => {
                let temporary = if destination == source {
                    16
                } else {
                    destination
                };
                let first = control & 3;
                self.code.push_u32(
                    0x4e00_0400
                        | ((4 | (u32::from(first) << 3)) << 16)
                        | (s << 5)
                        | u32::from(temporary),
                );
                for lane in 1..4 {
                    let from = (control >> (lane * 2)) & 3;
                    if from != first {
                        self.vector_insert(temporary, lane, source, from, 2);
                    }
                }
                self.vector_move(destination, temporary, SimdWidth::Quad)?;
            }
        }
        Ok(())
    }

    fn shuffle_words(
        &mut self,
        instruction: &Instruction,
        kind: VectorShuffle,
        destination: u8,
        source: u8,
        control: u8,
    ) -> Result<(), CompileError> {
        let source = if destination == source {
            self.vector_move(16, source, SimdWidth::Quad)?;
            self.shuffle_checkpoint(
                instruction,
                VectorCompletion::Shuffle {
                    kind,
                    destination,
                    left: 16,
                    source: 16,
                    control,
                },
            );
            16
        } else {
            self.vector_move(destination, source, SimdWidth::Quad)?;
            source
        };
        let first = kind.first();
        for lane in 0..4 {
            let from = (control >> (lane * 2)) & 3;
            if from != lane {
                self.vector_insert(destination, first + lane, source, first + from, 1);
            }
        }
        Ok(())
    }

    fn vector_insert(&mut self, destination: u8, lane: u8, source: u8, from: u8, size: u8) {
        let imm5 = (1 << size) | (u32::from(lane) << (size + 1));
        let imm4 = u32::from(from) << size;
        self.code.push_u32(
            0x6e00_0400
                | (imm5 << 16)
                | (imm4 << 11)
                | (u32::from(source) << 5)
                | u32::from(destination),
        );
    }
}
