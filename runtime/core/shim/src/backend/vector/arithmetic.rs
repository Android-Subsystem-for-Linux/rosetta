//! Packed 浮点一元运算与统一 MXCSR 环境/状态提交。
#![expect(
    clippy::too_many_arguments,
    reason = "发射入口直接接收 IR 的独立操作数，新增包装只会复制字段而没有实际职责"
)]
use super::*;
use crate::recovery::Location;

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
                // 精确 MIN/MAX 会就地 quiet 第二源，需要私有副本；快速路径与其余算术只读。
                if !self.x64_fast_nan && matches!(kind, VectorFpBinary::Min | VectorFpBinary::Max) {
                    self.vector_move(16, register, SimdWidth::Quad)?;
                    16
                } else {
                    register
                }
            }
            VectorSource::Memory { address, aligned } => {
                let bytes = if scalar { width.bits() / 8 } else { 16 };
                let Some(access) = self.vector_access(instruction, address, bytes, aligned)? else {
                    return Ok(());
                };
                let width = match width {
                    Width::Word if scalar => SimdWidth::Word,
                    Width::Double if scalar => SimdWidth::Double,
                    _ => SimdWidth::Quad,
                };
                self.vector_load(instruction, width, access);
                16
            }
        };
        if self.x64_fast_nan {
            return match kind {
                VectorFpBinary::Min | VectorFpBinary::Max => self.vector_fp_minmax_native(
                    instruction,
                    kind == VectorFpBinary::Min,
                    destination,
                    left,
                    right,
                    memory,
                    width,
                    scalar,
                ),
                VectorFpBinary::HorizontalSub => {
                    self.vector_fp_hsub_native(instruction, destination, left, right, memory, width)
                }
                VectorFpBinary::AddSub => self.vector_fp_addsub_native(
                    instruction,
                    destination,
                    left,
                    right,
                    memory,
                    width,
                ),
                _ => self.vector_fp_native(
                    instruction,
                    kind,
                    destination,
                    left,
                    right,
                    memory,
                    width,
                    scalar,
                ),
            };
        }
        let result = match kind {
            VectorFpBinary::Min => {
                self.vector_fp_minmax(instruction, true, scalar, left, right, width)?
            }
            VectorFpBinary::Max => {
                self.vector_fp_minmax(instruction, false, scalar, left, right, width)?
            }
            _ => {
                self.vector_fp_environment();
                let result = self.vector_fp_arithmetic(kind, scalar, left, right, width)?;
                self.vector_fp_status();
                self.vector_fp_faults(instruction);
                result
            }
        };
        self.vector_fp_checkpoint(
            instruction,
            memory,
            VectorCompletion::FpResult {
                destination,
                source: result,
                status: Location::Hardware(16),
            },
        );
        self.vector_fp_status_commit();
        self.vector_move(destination, result, SimdWidth::Quad)
    }

    /// 同 Box64 默认（fastnan）：原生指令按跟随 MXCSR 的 FPCR 舍入，异常标志累计在
    /// FPSR，不逐条提交，也不交付未屏蔽的 #XM。寄存器源的 packed 运算本身就是提交点；
    /// 标量结果先在 v17，INS 只替换目的低元素，此前目的未变，可以整条重做。内存源
    /// 读取成功后按捕获值完成，不重读。
    fn vector_fp_native(
        &mut self,
        instruction: &Instruction,
        kind: VectorFpBinary,
        destination: u8,
        left: u8,
        right: u8,
        memory: bool,
        width: Width,
        scalar: bool,
    ) -> Result<(), CompileError> {
        let word = Self::vector_fp_word(kind, width, scalar)?;
        if !scalar && !memory {
            self.vector_three_registers(word, destination, left, right);
            self.vector_fp_commit(instruction);
            return Ok(());
        }
        self.vector_three_registers(word, 17, left, right);
        self.vector_fp_finish_native(
            instruction,
            destination,
            17,
            memory,
            width,
            scalar.then_some(left),
        )
    }

    /// Packed MIN/MAX 快速路径：FCMGT + BSL 对 ±0.0 与任意 NaN 都返回第二源，
    /// 与 x86 结果一致（跳过逐 lane SNaN 检测与 MXCSR 提交）。
    fn vector_fp_minmax_native(
        &mut self,
        instruction: &Instruction,
        minimum: bool,
        destination: u8,
        left: u8,
        right: u8,
        memory: bool,
        width: Width,
        scalar: bool,
    ) -> Result<(), CompileError> {
        let compare = match width {
            Width::Word => 0x6ea0_e400,
            Width::Double => 0x6ee0_e400,
            _ => return Err(CompileError::Unsupported("packed FP min/max width")),
        };
        if minimum {
            self.vector_three_registers(compare, 18, right, left);
        } else {
            self.vector_three_registers(compare, 18, left, right);
        }
        self.vector_three_registers(0x6e60_1c00, 18, left, right);
        self.vector_fp_finish_native(
            instruction,
            destination,
            18,
            memory,
            width,
            scalar.then_some(left),
        )
    }

    fn vector_fp_hsub_native(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        right: u8,
        memory: bool,
        width: Width,
    ) -> Result<(), CompileError> {
        match width {
            Width::Word => {
                self.vector_three_registers(0x4e80_1800, 17, left, right);
                self.vector_three_registers(0x4e80_5800, 18, left, right);
            }
            Width::Double => {
                self.vector_three_registers(0x4ec0_1800, 17, left, right);
                self.vector_three_registers(0x4ec0_5800, 18, left, right);
            }
            _ => return Err(CompileError::Unsupported("horizontal FP sub width")),
        }
        let sub = Self::vector_fp_word(VectorFpBinary::Sub, width, false)?;
        if !memory {
            self.vector_three_registers(sub, destination, 17, 18);
            self.vector_fp_commit(instruction);
            return Ok(());
        }
        self.vector_three_registers(sub, 17, 17, 18);
        self.vector_fp_finish_native(instruction, destination, 17, true, width, None)
    }

    fn vector_fp_addsub_native(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        right: u8,
        memory: bool,
        width: Width,
    ) -> Result<(), CompileError> {
        let sub = Self::vector_fp_word(VectorFpBinary::Sub, width, false)?;
        let add = Self::vector_fp_word(VectorFpBinary::Add, width, false)?;
        self.vector_three_registers(sub, 17, left, right);
        self.vector_three_registers(add, 18, left, right);
        match width {
            Width::Word => {
                self.vector_three_registers(0x4e80_1800, 17, 17, 17);
                self.vector_three_registers(0x4e80_5800, 18, 18, 18);
                if !memory {
                    self.vector_three_registers(0x4e80_3800, destination, 17, 18);
                    self.vector_fp_commit(instruction);
                    return Ok(());
                }
                self.vector_three_registers(0x4e80_3800, 17, 17, 18);
            }
            Width::Double => {
                self.vector_insert(17, 1, 18, 1, 3);
            }
            _ => return Err(CompileError::Unsupported("FP addsub width")),
        }
        self.vector_fp_finish_native(instruction, destination, 17, memory, width, None)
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
            (VectorFpBinary::Add | VectorFpBinary::AddSub, Width::Word, false) => 0x4e20_d400,
            (VectorFpBinary::Add | VectorFpBinary::AddSub, Width::Double, false) => 0x4e60_d400,
            (VectorFpBinary::Sub, Width::Word, false) => 0x4ea0_d400,
            (VectorFpBinary::Sub, Width::Double, false) => 0x4ee0_d400,
            (VectorFpBinary::Mul, Width::Word, false) => 0x6e20_dc00,
            (VectorFpBinary::Mul, Width::Double, false) => 0x6e60_dc00,
            (VectorFpBinary::Div, Width::Word, false) => 0x6e20_fc00,
            (VectorFpBinary::Div, Width::Double, false) => 0x6e60_fc00,
            (VectorFpBinary::HorizontalAdd | VectorFpBinary::HorizontalSub, Width::Word, false) => {
                0x6e20_d400
            }
            (
                VectorFpBinary::HorizontalAdd | VectorFpBinary::HorizontalSub,
                Width::Double,
                false,
            ) => 0x6e60_d400,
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
                let Some(access) = self.vector_access(instruction, address, bytes, aligned)? else {
                    return Ok(());
                };
                let width = match kind {
                    VectorFpUnary::ScalarSquareRoot(Width::Word) => SimdWidth::Word,
                    VectorFpUnary::ScalarSquareRoot(Width::Double) => SimdWidth::Double,
                    _ => SimdWidth::Quad,
                };
                self.vector_load(instruction, width, access);
                16
            }
        };
        if kind == VectorFpUnary::Reciprocal {
            return self.vector_reciprocal(instruction, destination, source, memory);
        }
        let (VectorFpUnary::SquareRoot(width) | VectorFpUnary::ScalarSquareRoot(width)) = kind
        else {
            unreachable!("validated SQRT width")
        };
        let word = match kind {
            VectorFpUnary::SquareRoot(Width::Word) => 0x6ea1_f800,
            VectorFpUnary::SquareRoot(Width::Double) => 0x6ee1_f800,
            VectorFpUnary::ScalarSquareRoot(Width::Word) => 0x1e21_c000,
            VectorFpUnary::ScalarSquareRoot(Width::Double) => 0x1e61_c000,
            _ => return Err(CompileError::Unsupported("packed FP unary operation")),
        };
        if self.x64_fast_nan {
            if !scalar && !memory {
                self.vector_two_registers(word, destination, source);
                self.vector_fp_commit(instruction);
                return Ok(());
            }
            self.vector_two_registers(word, 17, source);
            return self.vector_fp_finish_native(
                instruction,
                destination,
                17,
                memory,
                width,
                scalar.then_some(left),
            );
        }
        self.vector_fp_environment();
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
        self.vector_fp_checkpoint(
            instruction,
            memory,
            VectorCompletion::FpResult {
                destination,
                source: result,
                status: Location::Hardware(16),
            },
        );
        self.vector_fp_status_commit();
        self.vector_move(destination, result, SimdWidth::Quad)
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
        self.vector_fp_checkpoint(instruction, memory, completion);
        let preserved = self.layout(Layout {
            complete_vector: Some(Box::new(completion)),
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
