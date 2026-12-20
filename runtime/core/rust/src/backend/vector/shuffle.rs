//! SSE立即数重排：编译期选择广播/交换或临时寄存器拼装，最后一条指令原子提交目的。
use super::*;

impl Compiler {
    pub(super) fn vector_shuffle(
        &mut self,
        instruction: &Instruction,
        kind: VectorShuffle,
        destination: u8,
        left: u8,
        source: VectorSource,
        control: u8,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "vector shuffle requires x64 scratch bank",
            ));
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        if matches!(
            kind,
            VectorShuffle::PackedSingles | VectorShuffle::PackedDoubles
        ) {
            return self.packed_shuffle(instruction, kind, destination, left, source, control);
        }
        let source = match source {
            VectorSource::Register(source) => {
                self.vector_index(source)?;
                source
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                16
            }
        };
        if control == 0xe4 {
            return self.vector_move(destination, source, SimdWidth::Quad);
        }
        if kind == VectorShuffle::Dwords {
            self.shuffle_dwords(destination, source, control)?;
        } else {
            self.shuffle_words(kind, destination, source, control)?;
        }
        Ok(())
    }

    fn packed_shuffle(
        &mut self,
        instruction: &Instruction,
        kind: VectorShuffle,
        destination: u8,
        left: u8,
        source: VectorSource,
        control: u8,
    ) -> Result<(), CompileError> {
        self.vector_move(17, left, SimdWidth::Quad)?;
        let source = match source {
            VectorSource::Register(source) => {
                self.vector_index(source)?;
                if source == left { 17 } else { source }
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                16
            }
        };
        let (lanes, bits, size) = if kind == VectorShuffle::PackedSingles {
            (4, 2, 2)
        } else {
            (2, 1, 3)
        };
        for lane in 0..lanes {
            let input = if lane < lanes / 2 { 17 } else { source };
            let from = (control >> (lane * bits)) & ((1 << bits) - 1);
            self.vector_insert(18, lane, input, from, size);
        }
        self.vector_move(destination, 18, SimdWidth::Quad)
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
                let first = control & 3;
                self.code
                    .push_u32(0x4e00_0400 | ((4 | (u32::from(first) << 3)) << 16) | (s << 5) | 17);
                for lane in 1..4 {
                    let from = (control >> (lane * 2)) & 3;
                    if from != first {
                        self.vector_insert(17, lane, source, from, 2);
                    }
                }
                self.vector_move(destination, 17, SimdWidth::Quad)?;
            }
        }
        Ok(())
    }

    fn shuffle_words(
        &mut self,
        kind: VectorShuffle,
        destination: u8,
        source: u8,
        control: u8,
    ) -> Result<(), CompileError> {
        self.vector_move(17, source, SimdWidth::Quad)?;
        let first = kind.first();
        for lane in 0..4 {
            let from = (control >> (lane * 2)) & 3;
            if from != lane {
                self.vector_insert(17, first + lane, source, first + from, 1);
            }
        }
        self.vector_move(destination, 17, SimdWidth::Quad)
    }
}
