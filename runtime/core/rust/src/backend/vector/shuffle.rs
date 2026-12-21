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
        if matches!(
            kind,
            VectorShuffle::PackedSingles | VectorShuffle::PackedDoubles
        ) {
            return self.packed_shuffle(instruction, kind, destination, left, source, control);
        }
        let Some(source) = self.load_vector_source(instruction, source, SimdWidth::Quad, true)?
        else {
            return Ok(());
        };
        if kind == VectorShuffle::Qwords {
            return self.shuffle_qwords(destination, source, control);
        }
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
        let Some(source) = self.load_vector_source(instruction, source, SimdWidth::Quad, true)?
        else {
            return Ok(());
        };
        let source = if source == left { 17 } else { source };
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

    fn shuffle_qwords(
        &mut self,
        destination: u8,
        source: u8,
        control: u8,
    ) -> Result<(), CompileError> {
        let (d, s) = (u32::from(destination), u32::from(source));
        match control & 3 {
            // DUP Vd.2D, Vn.D[0]
            0 => self.code.push_u32(0x4e08_0400 | (s << 5) | d),
            // EXT Vd.16B, Vn.16B, Vn.16B, #8
            1 => self.vector_ext(destination, source, source, 8),
            2 => self.vector_move(destination, source, SimdWidth::Quad)?,
            // DUP Vd.2D, Vn.D[1]
            _ => self.code.push_u32(0x4e18_0400 | (s << 5) | d),
        }
        Ok(())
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
