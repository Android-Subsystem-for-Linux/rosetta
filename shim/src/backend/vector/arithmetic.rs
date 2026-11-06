//! Packed 浮点一元运算与统一 MXCSR 环境/状态提交。
#![expect(
    clippy::too_many_arguments,
    reason = "发射入口直接接收 IR 的独立操作数，新增包装只会复制字段而没有实际职责"
)]
use super::*;
use crate::{recovery::Location, state::Frame};
use dynasmrt::DynasmLabelApi;

impl Compiler {
    pub(super) fn vector_fp_binary(
        &mut self,
        instruction: &Instruction,
        kind: VectorFpBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
        width: Width,
        scalar: bool,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let memory = matches!(right, VectorSource::Memory { .. });
        let right = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                // MIN/MAX 会就地 quiet 第二源，需要私有副本；其余算术只读。
                if matches!(kind, VectorFpBinary::Min | VectorFpBinary::Max) {
                    self.vector_move(16, register, SimdWidth::Quad)?;
                    16
                } else {
                    register
                }
            }
            VectorSource::Memory { address, aligned } => {
                let bytes = if scalar { width.bits() / 8 } else { 16 };
                if !self.vector_address(instruction, address, bytes, aligned)? {
                    return Ok(());
                }
                let width = match width {
                    Width::Word if scalar => SimdWidth::Word,
                    Width::Double if scalar => SimdWidth::Double,
                    _ => SimdWidth::Quad,
                };
                self.vector_load(instruction, width);
                16
            }
        };
        let native = self.x64_fast_nan
            && matches!(
                kind,
                VectorFpBinary::Add
                    | VectorFpBinary::Sub
                    | VectorFpBinary::Mul
                    | VectorFpBinary::Div
            );
        let result = match kind {
            VectorFpBinary::Min => {
                self.vector_fp_minmax(instruction, true, scalar, left, right, width)?
            }
            VectorFpBinary::Max => {
                self.vector_fp_minmax(instruction, false, scalar, left, right, width)?
            }
            _ if native => {
                // 同 Box64 默认（fastnan）：原生指令按跟随 MXCSR 的 FPCR 舍入，
                // 异常标志累计在 FPSR，不逐条提交，也不交付未屏蔽的 #XM。
                let result = self.vector_fp_native(kind, scalar, left, right, width)?;
                dynasm!(self.code; .arch aarch64; mov x16, xzr);
                result
            }
            _ => {
                self.vector_fp_environment();
                let result = self.vector_fp_arithmetic(kind, scalar, left, right, width)?;
                self.vector_fp_status();
                self.vector_fp_faults(instruction);
                result
            }
        };
        let completion = VectorCompletion::FpResult {
            destination,
            source: result,
            status: Location::Hardware(16),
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
        if !native {
            self.vector_fp_status_commit();
        }
        self.vector_move(destination, result, SimdWidth::Quad)
    }

    fn vector_fp_native(
        &mut self,
        kind: VectorFpBinary,
        scalar: bool,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<u8, CompileError> {
        self.vector_three_registers(Self::vector_fp_word(kind, width, scalar)?, 17, left, right);
        if scalar {
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(18, 0, 17, 0, if width == Width::Word { 2 } else { 3 });
            Ok(18)
        } else {
            Ok(17)
        }
    }

    fn vector_fp_arithmetic(
        &mut self,
        kind: VectorFpBinary,
        scalar: bool,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<u8, CompileError> {
        let word = Self::vector_fp_word(kind, width, scalar)?;
        match kind {
            VectorFpBinary::HorizontalAdd => {
                self.vector_fp_nan_pair_inputs(left, right, width)?;
                self.vector_three_registers(word, 17, left, right);
            }
            VectorFpBinary::HorizontalSub => {
                self.vector_fp_nan_pair_inputs(left, right, width)?;
                self.vector_move(23, 20, SimdWidth::Quad)?;
                self.vector_fp_nan_inputs(left, None, width)?;
                self.vector_fp_flip_lanes(18, left, width, 1);
                self.vector_fp_nan_inputs(right, None, width)?;
                self.vector_fp_flip_lanes(19, right, width, 1);
                self.vector_three_registers(word, 17, 18, 19);
                self.vector_move(20, 23, SimdWidth::Quad)?;
            }
            VectorFpBinary::AddSub => {
                self.vector_fp_nan_inputs(left, Some(right), width)?;
                self.vector_fp_flip_lanes(17, right, width, 0);
                self.vector_three_registers(word, 17, left, 17);
            }
            _ => {
                self.vector_fp_nan_inputs(left, Some(right), width)?;
                self.vector_three_registers(word, 17, left, right);
            }
        }
        self.vector_fp_indefinite(17, width)?;
        if scalar {
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(18, 0, 17, 0, if width == Width::Word { 2 } else { 3 });
            Ok(18)
        } else {
            Ok(17)
        }
    }

    fn vector_fp_word(
        kind: VectorFpBinary,
        width: Width,
        scalar: bool,
    ) -> Result<u32, CompileError> {
        Ok(match (kind, width, scalar) {
            (VectorFpBinary::Add, Width::Word, false) => 0x4e20_d400,
            (VectorFpBinary::Add, Width::Double, false) => 0x4e60_d400,
            (VectorFpBinary::Sub, Width::Word, false) => 0x4ea0_d400,
            (VectorFpBinary::Sub, Width::Double, false) => 0x4ee0_d400,
            (VectorFpBinary::Mul, Width::Word, false) => 0x6e20_dc00,
            (VectorFpBinary::Mul, Width::Double, false) => 0x6e60_dc00,
            (VectorFpBinary::Div, Width::Word, false) => 0x6e20_fc00,
            (VectorFpBinary::Div, Width::Double, false) => 0x6e60_fc00,
            (VectorFpBinary::HorizontalAdd, Width::Word, false) => 0x6e20_d400,
            (VectorFpBinary::HorizontalAdd, Width::Double, false) => 0x6e60_d400,
            (VectorFpBinary::HorizontalSub, Width::Word, false) => 0x6e20_d400,
            (VectorFpBinary::HorizontalSub, Width::Double, false) => 0x6e60_d400,
            (VectorFpBinary::AddSub, Width::Word, false) => 0x4e20_d400,
            (VectorFpBinary::AddSub, Width::Double, false) => 0x4e60_d400,
            (VectorFpBinary::Add, Width::Word, true) => 0x1e20_2800,
            (VectorFpBinary::Add, Width::Double, true) => 0x1e60_2800,
            (VectorFpBinary::Sub, Width::Word, true) => 0x1e20_3800,
            (VectorFpBinary::Sub, Width::Double, true) => 0x1e60_3800,
            (VectorFpBinary::Mul, Width::Word, true) => 0x1e20_0800,
            (VectorFpBinary::Mul, Width::Double, true) => 0x1e60_0800,
            (VectorFpBinary::Div, Width::Word, true) => 0x1e20_1800,
            (VectorFpBinary::Div, Width::Double, true) => 0x1e60_1800,
            _ => return Err(CompileError::Unsupported("packed FP arithmetic operation")),
        })
    }

    fn vector_fp_flip_lanes(&mut self, destination: u8, source: u8, width: Width, parity: u8) {
        self.vector_three_registers(0x6e20_1c00, destination, destination, destination);
        self.constant(23, 1_u64 << (width.bits() - 1));
        for lane in (parity..16 / (width.bits() / 8)).step_by(2) {
            self.vector_insert_general_lane(destination, lane, width, 23);
        }
        // NaN 不参与符号翻转，保留 x86 减法的原始 NaN 符号和 payload。
        self.vector_three_registers(0x4e20_1c00, destination, destination, 20);
        self.vector_three_registers(0x6e20_1c00, destination, source, destination);
    }

    fn vector_fp_minmax(
        &mut self,
        instruction: &Instruction,
        minimum: bool,
        scalar: bool,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<u8, CompileError> {
        let lanes = if scalar { 1 } else { 16 / (width.bits() / 8) };
        dynasm!(self.code; .arch aarch64; mov x16, xzr);
        self.vector_fp_nan_lanes(left, lanes, width, false)?;
        self.vector_fp_nan_lanes(right, lanes, width, true)?;
        self.vector_fp_invalid(instruction);
        let word = match width {
            Width::Word => 0x6ea0_e400,
            Width::Double => 0x6ee0_e400,
            _ => return Err(CompileError::Unsupported("packed FP min/max width")),
        };
        if minimum {
            self.vector_three_registers(word, 18, right, left);
        } else {
            self.vector_three_registers(word, 18, left, right);
        }
        self.vector_three_registers(0x6e60_1c00, 18, left, right);
        if scalar {
            self.vector_move(19, left, SimdWidth::Quad)?;
            self.vector_insert(19, 0, 18, 0, if width == Width::Word { 2 } else { 3 });
            Ok(19)
        } else {
            Ok(18)
        }
    }

    fn vector_fp_nan_lanes(
        &mut self,
        source: u8,
        lanes: u8,
        width: Width,
        quiet: bool,
    ) -> Result<(), CompileError> {
        let size = match width {
            Width::Word => 2,
            Width::Double => 3,
            _ => return Err(CompileError::Unsupported("packed FP NaN width")),
        };
        for lane in 0..lanes {
            self.vector_insert(17, 0, source, lane, size);
            self.vector_nan_kind(17, width)?;
            dynasm!(self.code; .arch aarch64; orr x16, x16, x23);
            if quiet {
                self.constant(
                    25,
                    if width == Width::Word {
                        0x0040_0000
                    } else {
                        0x0008_0000_0000_0000
                    },
                );
                dynasm!(self.code; .arch aarch64; mul x25, x25, x18);
                match width {
                    Width::Word => dynasm!(self.code; .arch aarch64;
                        fmov w26, s17;
                        orr w26, w26, w25;
                        fmov s17, w26
                    ),
                    Width::Double => dynasm!(self.code; .arch aarch64;
                        fmov x26, d17;
                        orr x26, x26, x25;
                        fmov d17, x26
                    ),
                    _ => unreachable!("validated FP NaN width"),
                }
                self.vector_insert(source, lane, 17, 0, size);
            }
        }
        Ok(())
    }

    pub(super) fn vector_fp_unary(
        &mut self,
        instruction: &Instruction,
        kind: VectorFpUnary,
        destination: u8,
        left: u8,
        source: VectorSource,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let scalar = matches!(kind, VectorFpUnary::ScalarSquareRoot(_));
        let memory = matches!(source, VectorSource::Memory { .. });
        let source = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let bytes = match kind {
                    VectorFpUnary::ScalarSquareRoot(width) => width.bits() / 8,
                    _ => 16,
                };
                if !self.vector_address(instruction, address, bytes, aligned)? {
                    return Ok(());
                }
                let width = match kind {
                    VectorFpUnary::ScalarSquareRoot(Width::Word) => SimdWidth::Word,
                    VectorFpUnary::ScalarSquareRoot(Width::Double) => SimdWidth::Double,
                    _ => SimdWidth::Quad,
                };
                self.vector_load(instruction, width);
                16
            }
        };
        if kind == VectorFpUnary::Reciprocal {
            return self.vector_reciprocal(instruction, destination, source, memory);
        }
        let width = match kind {
            VectorFpUnary::SquareRoot(width) | VectorFpUnary::ScalarSquareRoot(width) => width,
            _ => unreachable!("validated SQRT width"),
        };
        self.vector_fp_environment();
        let word = match kind {
            VectorFpUnary::SquareRoot(Width::Word) => 0x6ea1_f800,
            VectorFpUnary::SquareRoot(Width::Double) => 0x6ee1_f800,
            VectorFpUnary::ScalarSquareRoot(Width::Word) => 0x1e21_c000,
            VectorFpUnary::ScalarSquareRoot(Width::Double) => 0x1e61_c000,
            _ => return Err(CompileError::Unsupported("packed FP unary operation")),
        };
        self.vector_fp_nan_inputs(source, None, width)?;
        self.vector_two_registers(word, 17, source);
        self.vector_fp_indefinite(17, width)?;
        self.vector_fp_status();
        self.vector_fp_faults(instruction);
        let result = if scalar {
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(
                18,
                0,
                17,
                0,
                if kind == VectorFpUnary::ScalarSquareRoot(Width::Word) {
                    2
                } else {
                    3
                },
            );
            18
        } else {
            17
        };
        let completion = VectorCompletion::FpResult {
            destination,
            source: result,
            status: Location::Hardware(16),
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
        self.vector_fp_status_commit();
        self.vector_move(destination, result, SimdWidth::Quad)
    }

    pub(super) fn vector_round(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        source: VectorSource,
        width: Width,
        scalar: bool,
        control: u8,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("FP round width"));
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let memory = matches!(source, VectorSource::Memory { .. });
        let scalar_width = if width == Width::Word {
            SimdWidth::Word
        } else {
            SimdWidth::Double
        };
        match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(
                    16,
                    register,
                    if scalar {
                        scalar_width
                    } else {
                        SimdWidth::Quad
                    },
                )?;
            }
            VectorSource::Memory { address, aligned } => {
                let bytes = if scalar { width.bits() / 8 } else { 16 };
                if !self.vector_address(instruction, address, bytes, aligned)? {
                    return Ok(());
                }
                self.vector_load(
                    instruction,
                    if scalar {
                        scalar_width
                    } else {
                        SimdWidth::Quad
                    },
                );
            }
        }
        let fast = self.x64_fast_round.float_to_integer();
        if fast {
            // 同 Box64：FRINT 的取整结果、SNaN quiet 化与 NaN payload 都与 x86 一致；
            // MXCSR 模式由 FPCR 跟随（FRINTI），异常标志只累计在 FPSR。
            if control & 4 == 0 {
                self.vector_round_word(control & 3, scalar, width);
            } else {
                self.vector_two_registers(Self::vector_round_current(scalar, width), 17, 16);
            }
            if scalar && destination == left && self.vector_state.legacy() {
                self.vector_insert(
                    destination,
                    0,
                    17,
                    0,
                    if width == Width::Word { 2 } else { 3 },
                );
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                return Ok(());
            }
            dynasm!(self.code; .arch aarch64; mov x16, xzr);
        } else {
            self.vector_round_words(control, scalar, width);
            self.vector_round_status(control, width)?;
        }
        let result = if scalar {
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(18, 0, 17, 0, if width == Width::Word { 2 } else { 3 });
            18
        } else {
            17
        };
        if !fast {
            self.vector_fp_invalid(instruction);
            self.vector_fp_inexact(instruction);
        }
        let completion = VectorCompletion::FpResult {
            destination,
            source: result,
            status: Location::Hardware(16),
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
        if !fast {
            self.vector_fp_status_commit();
        }
        self.vector_move(destination, result, SimdWidth::Quad)
    }

    /// FRINTI：按当前 FPCR 舍入方向取整且不报告不精确。
    fn vector_round_current(scalar: bool, width: Width) -> u32 {
        match (width, scalar) {
            (Width::Word, true) => 0x1e27_c000,
            (Width::Double, true) => 0x1e67_c000,
            (Width::Word, false) => 0x6ea1_9800,
            _ => 0x6ee1_9800,
        }
    }

    fn vector_round_words(&mut self, control: u8, scalar: bool, width: Width) {
        if control & 4 == 0 {
            self.vector_round_word(control & 3, scalar, width);
            return;
        }
        self.load64(23, Frame::MXCSR);
        let nearest = self.code.new_dynamic_label();
        let down = self.code.new_dynamic_label();
        let up = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            ubfx x17, x23, 13, 2;
            cbz x17, =>nearest;
            cmp x17, 1;
            b.eq =>down;
            cmp x17, 2;
            b.eq =>up
        );
        self.vector_round_word(3, scalar, width);
        dynasm!(self.code; .arch aarch64; b =>done; =>nearest);
        self.vector_round_word(0, scalar, width);
        dynasm!(self.code; .arch aarch64; b =>done; =>down);
        self.vector_round_word(1, scalar, width);
        dynasm!(self.code; .arch aarch64; b =>done; =>up);
        self.vector_round_word(2, scalar, width);
        self.code.dynamic_label(done);
    }

    fn vector_round_word(&mut self, mode: u8, scalar: bool, width: Width) {
        let words = match (width, scalar) {
            (Width::Word, true) => [0x1e24_4000, 0x1e25_4000, 0x1e24_c000, 0x1e25_c000],
            (Width::Double, true) => [0x1e64_4000, 0x1e65_4000, 0x1e64_c000, 0x1e65_c000],
            (Width::Word, false) => [0x4e21_8800, 0x4e21_9800, 0x4ea1_8800, 0x4ea1_9800],
            (Width::Double, false) => [0x4e61_8800, 0x4e61_9800, 0x4ee1_8800, 0x4ee1_9800],
            _ => unreachable!("validated FP round width"),
        };
        self.vector_two_registers(words[usize::from(mode)], 17, 16);
    }

    fn vector_round_status(&mut self, control: u8, width: Width) -> Result<(), CompileError> {
        self.vector_nan_kind(16, width)?;
        dynasm!(self.code; .arch aarch64; mov x24, x18; mov x25, x23);
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64;
                fmov w17, s16;
                fmov w18, s17;
                cmp w17, w18
            ),
            Width::Double => dynasm!(self.code; .arch aarch64;
                fmov x17, d16;
                fmov x18, d17;
                cmp x17, x18
            ),
            _ => unreachable!("validated FP round width"),
        }
        dynasm!(self.code; .arch aarch64;
            cset w17, ne;
            mvn x18, x24;
            and x17, x17, x18;
            lsl x17, x17, 5;
            and x16, x25, 1;
            orr x16, x16, x17
        );
        if control & 8 != 0 {
            dynasm!(self.code; .arch aarch64; and x16, x16, 1);
        }
        Ok(())
    }

    fn vector_reciprocal(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: u8,
        memory: bool,
    ) -> Result<(), CompileError> {
        self.vector_move(16, source, SimdWidth::Quad)?;
        let completion = VectorCompletion::Reciprocal {
            destination,
            source: 16,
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
        let preserved = self.layout(Layout {
            complete_vector: Some(completion),
            fpcr: Some(Location::Hardware(16)),
            fpsr: Some(Location::Hardware(17)),
            ..Layout::default()
        });
        self.code.push_u32(0xd53b_4410);
        self.code.push_u32(0xd53b_4431);
        self.checkpoint(Pc::Guest(instruction.next_pc()), preserved, false);
        self.constant(23, 0x00c0_0000);
        self.code.push_u32(0xd53b_4412);
        dynasm!(self.code; .arch aarch64; bic x18, x18, x23);
        self.code.push_u32(0xd51b_4412);

        self.vector_splat_word(17, 0x3f80_0000);
        self.vector_three_registers(0x6e20_fc00, 17, 17, 16);

        self.vector_splat_word(19, 0x7fff_ffff);
        self.vector_three_registers(0x4e20_1c00, 18, 16, 19);
        self.vector_splat_word(19, 0x0080_0000);
        self.vector_three_registers(0x6ea0_3400, 20, 19, 18);
        self.vector_splat_word(19, 0x7f80_0000);
        self.vector_three_registers(0x6ea0_3400, 21, 18, 19);
        self.vector_splat_word(19, 0x7e80_0000);
        self.vector_three_registers(0x6ea0_3400, 22, 18, 19);
        self.vector_three_registers(0x4e60_1c00, 22, 22, 21);

        self.vector_splat_word(19, 0x8000_0000);
        self.vector_three_registers(0x4e20_1c00, 18, 16, 19);
        self.vector_splat_word(19, 0x7f80_0000);
        self.vector_three_registers(0x4ea0_1c00, 19, 19, 18);
        self.vector_splat_word(23, 0x0040_0000);
        self.vector_three_registers(0x4ea0_1c00, 23, 23, 16);

        self.vector_three_registers(0x6e60_1c00, 20, 19, 17);
        self.vector_three_registers(0x6e60_1c00, 22, 18, 20);
        self.vector_three_registers(0x6e60_1c00, 21, 23, 22);
        self.code.push_u32(0xd51b_4410);
        self.code.push_u32(0xd51b_4431);
        self.vector_move(destination, 21, SimdWidth::Quad)
    }

    fn vector_splat_word(&mut self, destination: u8, value: u32) {
        self.constant(23, u64::from(value));
        self.code
            .push_u32(0x4e04_0c00 | (23 << 5) | u32::from(destination));
    }
}
