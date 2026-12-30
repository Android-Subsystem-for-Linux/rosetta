//! SSE4.1 的选择、扩展、全零测试和整数 min/max。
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
        let Some(right) = self.load_vector_source(instruction, right, SimdWidth::Quad, true)?
        else {
            return Ok(());
        };
        let shift = match width {
            Width::Byte => 0x4f09_0400,
            Width::Word => 0x4f21_0400,
            Width::Double => 0x4f41_0400,
            _ => return Err(CompileError::Unsupported("SSE4.1 select width")),
        };
        self.vector_two_registers(shift, 17, mask);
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
        width: Width,
        control: u8,
    ) -> Result<(), CompileError> {
        let Some(right) = self.load_vector_source(instruction, right, SimdWidth::Quad, true)?
        else {
            return Ok(());
        };
        let src_mask = if width == Width::Double {
            (control >> 4) & 0x03
        } else {
            (control >> 4) & 0x0f
        };
        self.vector_move(19, right, SimdWidth::Quad)?;
        if src_mask == 0 {
            self.vector_zero(u32::from(destination));
            return Ok(());
        }
        self.vector_move(18, left, SimdWidth::Quad)?;
        if width == Width::Double {
            self.vector_dot_double_arithmetic(control)?;
        } else {
            self.vector_dot_single_arithmetic(control)?;
        }
        let final_pass = !self.vector_state.wide || self.vector_state.upper_pass;
        if self.vector_state.upper_pass {
            dynasm!(self.code; .arch aarch64; fmov x17, d27; orr x16, x16, x17);
        }
        if final_pass {
            self.vector_fp_faults(instruction);
            self.vector_fp_checkpoint(
                instruction,
                VectorCompletion::FpResult {
                    destination,
                    source: 17,
                    status: Location::Hardware(16),
                },
            );
            if !self.vector_state.wide {
                self.vector_fp_status_commit();
            }
        } else {
            dynasm!(self.code; .arch aarch64; fmov d27, x16);
        }
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    fn vector_dot_single_arithmetic(&mut self, control: u8) -> Result<(), CompileError> {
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
        Ok(())
    }

    fn vector_dot_double_arithmetic(&mut self, control: u8) -> Result<(), CompileError> {
        self.vector_fp_environment();
        let src_mask = (control >> 4) & 0x03;
        if src_mask != 0x03 {
            self.vector_qword_mask(20, 21, src_mask);
            self.vector_three_registers(0x4e20_1c00, 18, 18, 20);
            self.vector_three_registers(0x4e20_1c00, 19, 19, 20);
        }
        self.vector_fp_nan_inputs(18, Some(19), Width::Double)?;
        self.vector_three_registers(0x6e60_dc00, 17, 18, 19);
        self.vector_fp_indefinite(17, Width::Double)?;
        self.vector_fp_nan_pair_inputs(17, 17, Width::Double)?;
        self.vector_two_registers(0x7e70_d800, 17, 17); // faddp d17, v17.2d（同时清高 64 位）
        self.vector_fp_indefinite(17, Width::Double)?;
        match control & 0x03 {
            0 => self.vector_three_registers(0x6e20_1c00, 17, 17, 17),
            1 => {}
            2 => {
                self.vector_two_registers(0x4e08_0400, 17, 17);
                self.vector_qword_mask(20, 21, 2);
                self.vector_three_registers(0x4e20_1c00, 17, 17, 20);
            }
            _ => self.vector_two_registers(0x4e08_0400, 17, 17),
        }
        self.vector_fp_status();
        Ok(())
    }

    pub(super) fn vector_insert_float(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        source: VectorSource,
        control: u8,
    ) -> Result<(), CompileError> {
        let is_memory = matches!(source, VectorSource::Memory { .. });
        let load_width = if is_memory {
            SimdWidth::Word
        } else {
            SimdWidth::Quad
        };
        let Some(src) = self.load_vector_source(instruction, source, load_width, false)? else {
            return Ok(());
        };
        // Intel SDM：内存源忽略 imm8[7:6]（count_s），恒取载入的单个 32 位元素（lane 0）。
        let src_lane = if is_memory { 0 } else { (control >> 6) & 3 };
        let dst_lane = (control >> 4) & 3;
        let zmask = control & 0x0f;
        self.vector_move(17, left, SimdWidth::Quad)?;
        self.vector_insert(17, dst_lane, src, src_lane, 2);
        if zmask == 0x0f {
            self.vector_zero(17);
        } else if zmask != 0 {
            self.vector_dword_mask(18, 19, !zmask & 0x0f);
            self.vector_three_registers(0x4e20_1c00, 17, 17, 18);
        }
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    pub(super) fn vector_mpsadbw(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
        control: u8,
    ) -> Result<(), CompileError> {
        let b_off = (control & 3) * 4;
        let a_off = ((control >> 2) & 1) * 4;
        for k in 0..4u8 {
            let a_shift = a_off + k;
            let a_reg = if a_shift == 0 {
                left
            } else {
                self.vector_ext(18, left, left, a_shift);
                18
            };
            let b_idx = b_off + k;
            // DUP V19.8B, V(right).B[b_idx]
            self.code
                .push_u32(0x0e01_0400 | (u32::from(b_idx) << 17) | (u32::from(right) << 5) | 19);
            if k == 0 {
                dynasm!(self.code; .arch aarch64; uabdl v20.h8, V(a_reg).b8, v19.b8);
            } else {
                dynasm!(self.code; .arch aarch64; uabal v20.h8, V(a_reg).b8, v19.b8);
            }
        }
        self.vector_move(destination, 20, SimdWidth::Quad)
    }

    pub(super) fn vector_phminposuw(
        &mut self,
        destination: u8,
        source: u8,
    ) -> Result<(), CompileError> {
        // 将 (val << 16) | lane_idx 做无符号 32 位最小值归约，自动按最小下标打破平局。
        dynasm!(self.code; .arch aarch64
            ; uxtl v17.s4, V(source).h4
            ; uxtl2 v18.s4, V(source).h8
            ; shl v17.s4, v17.s4, 16
            ; shl v18.s4, v18.s4, 16
        );
        self.constant(23, 0x0000_0001_0000_0000);
        dynasm!(self.code; .arch aarch64; fmov d19, x23);
        self.constant(23, 0x0000_0003_0000_0002);
        self.vector_insert_general_lane(19, 1, Width::Double, 23);
        self.constant(23, 0x0000_0005_0000_0004);
        dynasm!(self.code; .arch aarch64; fmov d20, x23);
        self.constant(23, 0x0000_0007_0000_0006);
        self.vector_insert_general_lane(20, 1, Width::Double, 23);
        dynasm!(self.code; .arch aarch64
            ; orr v17.b16, v17.b16, v19.b16
            ; orr v18.b16, v18.b16, v20.b16
            ; umin v17.s4, v17.s4, v18.s4
            ; uminv s17, v17.s4
            ; fmov w23, s17
            ; ror w23, w23, 16
            ; fmov s17, w23
        );
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    fn vector_qword_mask(&mut self, destination: u8, temporary: u8, control: u8) {
        self.constant(23, if control & 1 != 0 { u64::MAX } else { 0 });
        dynasm!(self.code; .arch aarch64; fmov D(destination), x23);
        self.constant(23, if control & 2 != 0 { u64::MAX } else { 0 });
        dynasm!(self.code; .arch aarch64; fmov D(temporary), x23);
        self.vector_insert(destination, 1, temporary, 0, 3);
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
        let source_bytes = (16 * u16::from(from.bits()) / u16::from(to.bits())) as u8;
        let load_width = match source_bytes {
            2 => SimdWidth::Half,
            4 => SimdWidth::Word,
            8 => SimdWidth::Double,
            _ => return Err(CompileError::Unsupported("SSE4.1 widening load")),
        };
        let memory = matches!(source, VectorSource::Memory { .. });
        let Some(mut source) = self.load_vector_source(instruction, source, load_width, false)?
        else {
            return Ok(());
        };
        if self.vector_state.upper_pass && !memory {
            self.vector_ext(17, source, source, source_bytes);
            source = 17;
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
        sign_width: Option<Width>,
    ) -> Result<(), CompileError> {
        let Some(right) = self.load_vector_source(instruction, right, SimdWidth::Quad, true)?
        else {
            return Ok(());
        };
        self.vector_three_registers(0x4e20_1c00, 17, left, right);
        self.vector_three_registers(0x4e60_1c00, 18, right, left);
        match sign_width {
            Some(Width::Word) => dynasm!(self.code; .arch aarch64
                ; ushr v17.s4, v17.s4, 31
                ; ushr v18.s4, v18.s4, 31
            ),
            Some(Width::Double) => dynasm!(self.code; .arch aarch64
                ; ushr v17.d2, v17.d2, 63
                ; ushr v18.d2, v18.d2, 63
            ),
            None => {}
            Some(_) => return Err(CompileError::Unsupported("vector test sign width")),
        }
        self.vector_test_zero(17, 23);
        self.vector_test_zero(18, 24);
        if self.vector_state.wide && !self.vector_state.upper_pass {
            dynasm!(self.code; .arch aarch64;
                fmov d24, x23;
                fmov d25, x24
            );
            return Ok(());
        }
        if self.vector_state.upper_pass {
            dynasm!(self.code; .arch aarch64;
                fmov x17, d24;
                and x23, x23, x17;
                fmov x17, d25;
                and x24, x24, x17
            );
        }
        self.load64(25, Frame::FLAGS);
        self.constant(17, 0x8d5);
        dynasm!(self.code; .arch aarch64;
            bic x25, x25, x17;
            orr x25, x25, x24;
            orr x25, x25, x23, lsl 6
        );
        self.known_flags = None;
        if !self.vector_state.wide {
            self.vector_commit_flags(instruction);
        }
        Ok(())
    }

    pub(super) fn vector_commit_flags(&mut self, instruction: &Instruction) {
        let layout = self.layout(Layout {
            preserve_deferred: true,
            complete_vector: Some(Box::new(VectorCompletion::FlagsAndStatus {
                flags: Location::Hardware(25),
                status: Location::Constant(0),
            })),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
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
