//! SSE4.1 的选择、扩展、全零测试和整数 min/max。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::{recovery::Location, state::Frame};

impl Compiler {
    pub(super) fn vector_select(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        right: VectorSource,
        mask: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(left)?;
        self.vector_index(mask)?;
        let memory = matches!(right, VectorSource::Memory { .. });
        let right = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                16
            }
        };
        let shift = match width {
            Width::Byte => 0x4f09_0400,
            Width::Word => 0x4f21_0400,
            Width::Double => 0x4f41_0400,
            _ => return Err(CompileError::Unsupported("SSE4.1 select width")),
        };
        self.vector_two_registers(shift, 17, mask);
        if memory {
            self.vector_capture(
                instruction,
                VectorCompletion::Select {
                    destination,
                    left,
                    right: 16,
                    mask,
                    width,
                },
            );
        }
        self.vector_three_registers(0x6e60_1c00, 17, right, left);
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    pub(super) fn vector_blend_immediate(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
        width: Width,
        control: u8,
    ) -> Result<(), CompileError> {
        let mut lanes = [0_u64; 2];
        for lane in 0..128 / width.bits() {
            if control & (1 << lane) != 0 {
                let bit = lane * width.bits();
                lanes[usize::from(bit / 64)] |= (u64::MAX >> (64 - width.bits())) << (bit % 64);
            }
        }
        self.constant(23, lanes[0]);
        dynasm!(self.code; .arch aarch64; fmov d17, x23);
        self.constant(23, lanes[1]);
        dynasm!(self.code; .arch aarch64; fmov d18, x23);
        self.vector_insert(17, 1, 18, 0, 3);
        self.vector_three_registers(0x6e60_1c00, 17, right, left);
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    pub(super) fn vector_align(&mut self, destination: u8, left: u8, right: u8, control: u8) {
        if control >= 32 {
            self.vector_three_registers(0x6e20_1c00, destination, destination, destination);
        } else if control >= 16 {
            self.vector_three_registers(0x6e20_1c00, 17, 17, 17);
            self.vector_three_registers(
                0x6e00_0000 | (u32::from(control - 16) << 11),
                destination,
                left,
                17,
            );
        } else {
            self.vector_three_registers(
                0x6e00_0000 | (u32::from(control) << 11),
                destination,
                right,
                left,
            );
        }
    }

    pub(super) fn vector_dot_product(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        right: VectorSource,
        control: u8,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let memory = matches!(right, VectorSource::Memory { .. });
        match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(19, register, SimdWidth::Quad)?;
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                self.vector_move(19, 16, SimdWidth::Quad)?;
            }
        }
        self.vector_move(18, left, SimdWidth::Quad)?;
        let completion = if control & 0xf0 == 0 {
            self.vector_three_registers(0x6e20_1c00, 17, 17, 17);
            dynasm!(self.code; .arch aarch64; mov x16, xzr);
            VectorCompletion::Move {
                destination,
                source: 17,
            }
        } else {
            self.vector_dot_arithmetic(instruction, control)?;
            VectorCompletion::FpResult {
                destination,
                source: 17,
                status: Location::Hardware(16),
            }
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
        if control & 0xf0 != 0 {
            self.vector_fp_status_commit();
        }
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    fn vector_dot_arithmetic(
        &mut self,
        instruction: &Instruction,
        control: u8,
    ) -> Result<(), CompileError> {
        self.vector_fp_environment();
        if control & 0xf0 != 0xf0 {
            self.vector_dword_mask(20, 21, control >> 4);
            self.vector_three_registers(0x4e20_1c00, 18, 18, 20);
            self.vector_three_registers(0x4e20_1c00, 19, 19, 20);
        }
        self.vector_fp_nan_inputs(18, Some(19), Width::Word)?;
        self.vector_three_registers(0x6e20_dc00, 17, 18, 19);
        self.vector_fp_indefinite(17, Width::Word)?;
        self.vector_fp_nan_pair_inputs(17, 17, Width::Word)?;
        self.vector_three_registers(0x6e20_d400, 17, 17, 17);
        self.vector_fp_indefinite(17, Width::Word)?;
        self.vector_fp_nan_pair_inputs(17, 17, Width::Word)?;
        self.vector_two_registers(0x7e30_d800, 17, 17);
        self.vector_fp_indefinite(17, Width::Word)?;
        match control & 0x0f {
            0 => self.vector_three_registers(0x6e20_1c00, 17, 17, 17),
            15 => self.vector_two_registers(0x4e04_0400, 17, 17),
            mask => {
                self.vector_two_registers(0x4e04_0400, 17, 17);
                self.vector_dword_mask(20, 21, mask);
                self.vector_three_registers(0x4e20_1c00, 17, 17, 20);
            }
        }
        self.vector_fp_status();
        self.vector_fp_faults(instruction);
        Ok(())
    }

    fn vector_dword_mask(&mut self, destination: u8, temporary: u8, control: u8) {
        let mut lanes = [0_u64; 2];
        for lane in 0..4 {
            if control & (1 << lane) != 0 {
                lanes[lane / 2] |= u64::from(u32::MAX) << ((lane % 2) * 32);
            }
        }
        self.constant(23, lanes[0]);
        dynasm!(self.code; .arch aarch64; fmov D(destination), x23);
        self.constant(23, lanes[1]);
        dynasm!(self.code; .arch aarch64; fmov D(temporary), x23);
        self.vector_insert(destination, 1, temporary, 0, 3);
    }

    pub(super) fn vector_lane_minmax(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
        width: Width,
        signed: bool,
        maximum: bool,
    ) -> Result<(), CompileError> {
        let size = match width {
            Width::Byte => 0,
            Width::Half => 1,
            Width::Word => 2,
            _ => return Err(CompileError::Unsupported("SSE4.1 integer min/max width")),
        };
        let word = match (signed, maximum) {
            (true, false) => 0x4e20_6c00,
            (true, true) => 0x4e20_6400,
            (false, false) => 0x6e20_6c00,
            (false, true) => 0x6e20_6400,
        };
        self.vector_three_registers(word | (size << 22), destination, left, right);
        Ok(())
    }

    pub(super) fn vector_widen(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: VectorSource,
        from: Width,
        to: Width,
        signed: bool,
    ) -> Result<(), CompileError> {
        if from.bits() >= to.bits() {
            return Err(CompileError::Unsupported("SSE4.1 widening direction"));
        }
        self.vector_index(destination)?;
        let source_bytes = (16 * u16::from(from.bits()) / u16::from(to.bits())) as u8;
        let memory = matches!(source, VectorSource::Memory { .. });
        let mut source = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, .. } => {
                let width = match source_bytes {
                    2 => SimdWidth::Half,
                    4 => SimdWidth::Word,
                    8 => SimdWidth::Double,
                    _ => return Err(CompileError::Unsupported("SSE4.1 widening load")),
                };
                let Some(access) = self.vector_access(instruction, address, source_bytes, false)?
                else {
                    return Ok(());
                };
                self.vector_load(instruction, width, access);
                16
            }
        };
        if self.vector_state.upper_pass && !memory {
            self.vector_ext(17, source, source, source_bytes);
            source = 17;
        }
        if memory {
            self.vector_capture(
                instruction,
                VectorCompletion::Widen {
                    destination,
                    source: 16,
                    from,
                    to,
                    signed,
                },
            );
        }
        let mut current = from;
        while current != to {
            let base = match (current, signed) {
                (Width::Byte, true) => 0x0f08_a400,
                (Width::Half, true) => 0x0f10_a400,
                (Width::Word, true) => 0x0f20_a400,
                (Width::Byte, false) => 0x2f08_a400,
                (Width::Half, false) => 0x2f10_a400,
                (Width::Word, false) => 0x2f20_a400,
                _ => return Err(CompileError::Unsupported("SSE4.1 widening width")),
            };
            self.vector_two_registers(base, 17, source);
            source = 17;
            current = match current {
                Width::Byte => Width::Half,
                Width::Half => Width::Word,
                Width::Word => Width::Double,
                Width::Double => unreachable!("checked widening direction"),
            };
        }
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    pub(super) fn vector_test(
        &mut self,
        instruction: &Instruction,
        left: u8,
        right: VectorSource,
    ) -> Result<(), CompileError> {
        self.vector_index(left)?;
        let memory = matches!(right, VectorSource::Memory { .. });
        let right = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                16
            }
        };
        self.vector_three_registers(0x4e20_1c00, 17, left, right);
        self.vector_three_registers(0x4e60_1c00, 18, right, left);
        self.vector_test_zero(17, 23);
        self.vector_test_zero(18, 24);
        let completion = VectorCompletion::Test { left, right };
        if memory {
            self.vector_capture(instruction, completion);
        } else {
            let layout = self.layout(Layout {
                complete_vector: Some(Box::new(completion)),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        }
        self.load64(25, Frame::FLAGS);
        if self.vector_state.upper_pass {
            self.constant(17, !0x8d5);
            dynasm!(self.code; .arch aarch64;
                and x17, x25, x17;
                and x26, x25, #0x40;
                and x25, x25, #1;
                and x25, x25, x24;
                and x26, x26, x23, lsl 6;
                orr x25, x25, x26;
                orr x25, x25, x17
            );
        } else {
            self.constant(17, 0x8d5);
            dynasm!(self.code; .arch aarch64;
                bic x25, x25, x17;
                orr x25, x25, x24;
                orr x25, x25, x23, lsl 6
            );
        }
        self.store64(25, Frame::FLAGS);
        let deferred = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64;
            stp xzr, xzr, [x28, deferred];
            stp xzr, xzr, [x28, deferred + 16];
            mov x19, xzr;
            mov x20, xzr;
            mov x21, xzr;
            mov x22, xzr
        );
        self.known_flags = None;
        Ok(())
    }

    fn vector_test_zero(&mut self, vector: u8, destination: u8) {
        self.vector_two_registers(0x4ee0_9800, vector, vector);
        self.vector_two_registers(0x0e61_2800, vector, vector);
        dynasm!(self.code; .arch aarch64;
            fmov X(destination), D(vector);
            mvn X(destination), X(destination);
            cmp X(destination), xzr;
            cset W(destination), eq
        );
    }
}
