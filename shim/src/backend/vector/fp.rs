//! 标量浮点转换与比较共用的 NaN 分类和 MXCSR 状态提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::{recovery::Location, state::Frame};
use dynasmrt::DynasmLabelApi;

impl Compiler {
    pub(super) fn vector_convert(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        source: VectorSource,
        from: Width,
        to: Width,
    ) -> Result<(), CompileError> {
        if !matches!(
            (from, to),
            (Width::Word, Width::Double) | (Width::Double, Width::Word)
        ) {
            return Err(CompileError::Unsupported("scalar FP conversion width"));
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let memory = matches!(source, VectorSource::Memory { .. });
        match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                let width = if from == Width::Word {
                    SimdWidth::Word
                } else {
                    SimdWidth::Double
                };
                self.vector_move(16, register, width)?;
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, from.bits() / 8, aligned)? {
                    return Ok(());
                }
                self.vector_load(
                    instruction,
                    if from == Width::Word {
                        SimdWidth::Word
                    } else {
                        SimdWidth::Double
                    },
                );
            }
        }
        self.vector_nan_kind(16, from)?;
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.vector_fp_invalid(instruction);
        if to == Width::Word {
            dynasm!(self.code; .arch aarch64; mov x26, x16);
            self.code.push_u32(0xd53b_4419);
            let layout = self.layout(Layout {
                fpcr: Some(Location::Hardware(25)),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            self.vector_fp_environment();
        }
        if to == Width::Double {
            dynasm!(self.code; .arch aarch64; fcvt d17, s16);
        } else {
            dynasm!(self.code; .arch aarch64; fcvt s17, d16);
        }
        if to == Width::Double {
            self.vector_capture(
                instruction,
                VectorCompletion::Convert {
                    destination,
                    left,
                    source: 16,
                    from,
                    to,
                },
            );
        } else {
            self.vector_fp_status();
            dynasm!(self.code; .arch aarch64; orr x16, x16, x26);
            self.vector_fp_faults(instruction);
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(18, 0, 17, 0, 2);
            let completion = VectorCompletion::FpResult {
                destination,
                source: 18,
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
        }
        self.vector_fp_status_commit();
        if to == Width::Word {
            self.vector_move(destination, 18, SimdWidth::Quad)?;
        } else if left == destination {
            self.vector_insert(destination, 0, 17, 0, 3);
        } else {
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(18, 0, 17, 0, 3);
            self.vector_move(destination, 18, SimdWidth::Quad)?;
        }
        Ok(())
    }

    pub(super) fn vector_minmax(
        &mut self,
        instruction: &Instruction,
        minimum: bool,
        destination: u8,
        left: u8,
        right: VectorSource,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported("x64 MIN/MAX in non-x64 source"));
        }
        let scalar = match width {
            Width::Word => SimdWidth::Word,
            Width::Double => SimdWidth::Double,
            _ => return Err(CompileError::Unsupported("scalar MIN/MAX width")),
        };
        let memory = matches!(right, VectorSource::Memory { .. });
        match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(16, register, scalar)?;
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, width.bits() / 8, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, scalar);
            }
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        self.vector_move(17, left, scalar)?;
        self.vector_nan_kind(17, width)?;
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.vector_nan_kind(16, width)?;
        dynasm!(self.code; .arch aarch64;
            mov x24, x23;
            orr x16, x16, x24
        );
        self.vector_fp_invalid(instruction);
        self.vector_minmax_result(width, minimum);
        let completion = VectorCompletion::ScalarResult {
            destination,
            left,
            source: 17,
            width,
            invalid: Location::Hardware(16),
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
        if left == destination {
            self.vector_insert(
                destination,
                0,
                17,
                0,
                if width == Width::Word { 2 } else { 3 },
            );
        } else {
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(18, 0, 17, 0, if width == Width::Word { 2 } else { 3 });
            self.vector_move(destination, 18, SimdWidth::Quad)?;
        }
        Ok(())
    }

    fn vector_minmax_result(&mut self, width: Width, minimum: bool) {
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64; fcmp s17, s16),
            Width::Double => dynasm!(self.code; .arch aarch64; fcmp d17, d16),
            _ => unreachable!("validated MIN/MAX width"),
        }
        match (width, minimum) {
            (Width::Word, true) => dynasm!(self.code; .arch aarch64; fcsel s17, s17, s16, mi),
            (Width::Word, false) => dynasm!(self.code; .arch aarch64; fcsel s17, s17, s16, gt),
            (Width::Double, true) => dynasm!(self.code; .arch aarch64; fcsel d17, d17, d16, mi),
            (Width::Double, false) => dynasm!(self.code; .arch aarch64; fcsel d17, d17, d16, gt),
            _ => unreachable!("validated MIN/MAX width"),
        }
        self.constant(
            25,
            if width == Width::Word {
                0x0040_0000
            } else {
                0x0008_0000_0000_0000
            },
        );
        dynasm!(self.code; .arch aarch64; mul x24, x24, x25);
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64;
                fmov w26, s17;
                orr w26, w26, w24;
                fmov s17, w26
            ),
            Width::Double => dynasm!(self.code; .arch aarch64;
                fmov x26, d17;
                orr x26, x26, x24;
                fmov d17, x26
            ),
            _ => unreachable!("validated MIN/MAX width"),
        }
    }

    pub(super) fn vector_to_integer(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        source: VectorSource,
        from: Width,
        width: Width,
        truncate: bool,
    ) -> Result<(), CompileError> {
        let scalar = match from {
            Width::Word => SimdWidth::Word,
            Width::Double => SimdWidth::Double,
            _ => return Err(CompileError::Unsupported("scalar integer source width")),
        };
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported(
                "scalar integer destination width",
            ));
        }
        let memory = matches!(source, VectorSource::Memory { .. });
        match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(16, register, scalar)?;
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, from.bits() / 8, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, scalar);
            }
        }
        let fast = self.x64_fast_round.float_to_integer();
        if fast {
            self.vector_integer_native(from, width, truncate);
        } else {
            self.vector_nan_kind(16, from)?;
            dynasm!(self.code; .arch aarch64; mov x24, x18);
            if width == Width::Double {
                self.vector_integer_i64_range(from);
            }
            self.vector_integer_round(from, truncate);
            if width == Width::Word {
                self.vector_integer_i32_range();
            }
            self.vector_integer_status(from, width);
            self.vector_fp_invalid(instruction);
            self.vector_fp_inexact(instruction);
        }
        let completion = VectorCompletion::ToInteger {
            destination,
            value: Location::Hardware(25),
            status: Location::Hardware(16),
            width,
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
        self.write(destination, 25, width)?;
        Ok(())
    }

    /// 原生 v16→x25：非截断形式先按 FPCR（与 MXCSR.RC 一致）取整。FCVTZS 饱和，
    /// NaN 与超出目的宽度的值改成 x86 的 indefinite；x16=0 表示不提交 MXCSR 标志。
    fn vector_integer_native(&mut self, from: Width, width: Width, truncate: bool) {
        match (from, truncate) {
            (Width::Word, false) => dynasm!(self.code; .arch aarch64; frinti s16, s16),
            (Width::Double, false) => dynasm!(self.code; .arch aarch64; frinti d16, d16),
            _ => {}
        }
        match from {
            Width::Word => dynasm!(self.code; .arch aarch64; fcvtzs x25, s16; fcmp s16, s16),
            _ => dynasm!(self.code; .arch aarch64; fcvtzs x25, d16; fcmp d16, d16),
        }
        if width == Width::Word {
            // 不是 NaN 且 64 位结果可由 32 位符号扩展得到时保留，否则为 0x80000000。
            dynasm!(self.code; .arch aarch64;
                sxtw x17, w25;
                ccmp x25, x17, 0, vc;
                mov w17, 0x8000_0000;
                csel w25, w25, w17, eq
            );
        } else {
            // 正向饱和值 i64::MAX 不可能由 double/float 精确得到；负向饱和本身就是 indefinite。
            dynasm!(self.code; .arch aarch64;
                orr x17, xzr, 0x7fff_ffff_ffff_ffff;
                ccmp x25, x17, 4, vc;
                orr x17, xzr, 0x8000_0000_0000_0000;
                csel x25, x17, x25, eq
            );
        }
        dynasm!(self.code; .arch aarch64; mov x16, xzr);
    }

    pub(super) fn vector_to_packed_integer(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: VectorSource,
        from: Width,
        truncate: bool,
    ) -> Result<(), CompileError> {
        if !matches!(from, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("packed integer source width"));
        }
        self.vector_index(destination)?;
        let memory = matches!(source, VectorSource::Memory { .. });
        match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(18, register, SimdWidth::Quad)?;
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                self.vector_move(18, 16, SimdWidth::Quad)?;
            }
        }
        if !self.vector_state.upper_pass {
            self.vector_three_registers(0x6e20_1c00, 19, 19, 19);
        }
        if from == Width::Double {
            self.vector_zero(20);
        }
        for lane in 0..if from == Width::Word { 4 } else { 2 } {
            self.vector_insert(16, 0, 18, lane, if from == Width::Word { 2 } else { 3 });
            self.vector_nan_kind(16, from)?;
            dynasm!(self.code; .arch aarch64; mov x24, x18);
            self.vector_integer_round(from, truncate);
            self.vector_integer_i32_range();
            self.vector_integer_status(from, Width::Word);
            self.vector_insert_general_lane(20, lane, Width::Word, 25);
            dynasm!(self.code; .arch aarch64;
                fmov w26, s19;
                orr w26, w26, w16;
                fmov s19, w26
            );
        }
        dynasm!(self.code; .arch aarch64; fmov w16, s19);
        self.vector_fp_invalid(instruction);
        self.vector_fp_inexact(instruction);
        let completion = VectorCompletion::FpResult {
            destination,
            source: 20,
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
        if !self.vector_state.wide {
            self.vector_fp_status_commit();
        }
        self.vector_move(destination, 20, SimdWidth::Quad)
    }

    fn vector_integer_i64_range(&mut self, from: Width) {
        for (positive, single, double) in [
            (true, 0x5f00_0000, 0x43e0_0000_0000_0000),
            (false, 0xdf00_0000, 0xc3e0_0000_0000_0000),
        ] {
            self.constant(23, if from == Width::Word { single } else { double });
            match from {
                Width::Word => dynasm!(self.code; .arch aarch64;
                    fmov s17, w23;
                    fcmp s16, s17
                ),
                Width::Double => dynasm!(self.code; .arch aarch64;
                    fmov d17, x23;
                    fcmp d16, d17
                ),
                _ => unreachable!("validated integer source"),
            }
            if positive {
                dynasm!(self.code; .arch aarch64; cset w17, ge);
            } else {
                dynasm!(self.code; .arch aarch64; cset w17, mi);
            }
            dynasm!(self.code; .arch aarch64; orr x24, x24, x17);
        }
    }

    fn vector_integer_i32_range(&mut self) {
        for (bound, greater) in [(i32::MAX as i64, true), (i32::MIN as i64, false)] {
            self.constant(23, bound as u64);
            dynasm!(self.code; .arch aarch64; cmp x25, x23);
            if greater {
                dynasm!(self.code; .arch aarch64; cset w17, gt);
            } else {
                dynasm!(self.code; .arch aarch64; cset w17, lt);
            }
            dynasm!(self.code; .arch aarch64; orr x24, x24, x17);
        }
    }

    fn vector_integer_round(&mut self, from: Width, truncate: bool) {
        if truncate {
            self.vector_integer_round_word(from, 3);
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
        self.vector_integer_round_word(from, 3);
        dynasm!(self.code; .arch aarch64; b =>done; =>nearest);
        self.vector_integer_round_word(from, 0);
        dynasm!(self.code; .arch aarch64; b =>done; =>down);
        self.vector_integer_round_word(from, 1);
        dynasm!(self.code; .arch aarch64; b =>done; =>up);
        self.vector_integer_round_word(from, 2);
        self.code.dynamic_label(done);
    }

    fn vector_integer_round_word(&mut self, from: Width, mode: u8) {
        match (from, mode) {
            (Width::Word, 0) => dynasm!(self.code; .arch aarch64; fcvtns x25, s16),
            (Width::Word, 1) => dynasm!(self.code; .arch aarch64; fcvtms x25, s16),
            (Width::Word, 2) => dynasm!(self.code; .arch aarch64; fcvtps x25, s16),
            (Width::Word, 3) => dynasm!(self.code; .arch aarch64; fcvtzs x25, s16),
            (Width::Double, 0) => dynasm!(self.code; .arch aarch64; fcvtns x25, d16),
            (Width::Double, 1) => dynasm!(self.code; .arch aarch64; fcvtms x25, d16),
            (Width::Double, 2) => dynasm!(self.code; .arch aarch64; fcvtps x25, d16),
            (Width::Double, 3) => dynasm!(self.code; .arch aarch64; fcvtzs x25, d16),
            _ => unreachable!("validated scalar integer rounding"),
        }
    }

    fn vector_integer_status(&mut self, from: Width, width: Width) {
        match from {
            Width::Word => dynasm!(self.code; .arch aarch64;
                scvtf s17, x25;
                fcmp s16, s17
            ),
            Width::Double => dynasm!(self.code; .arch aarch64;
                scvtf d17, x25;
                fcmp d16, d17
            ),
            _ => unreachable!("validated integer source"),
        }
        let valid = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64;
            cset w26, ne;
            mvn x17, x24;
            and x26, x26, x17;
            lsl x26, x26, 5;
            and x16, x24, 1;
            orr x16, x16, x26
        );
        self.zero_condition(24, false, false, valid);
        self.constant(
            25,
            if width == Width::Word {
                0x8000_0000
            } else {
                1 << 63
            },
        );
        self.code.dynamic_label(valid);
    }

    /// 输出 x18=任意 NaN、x23=SNaN；不依赖宿主 FPSR 的 NaN 模式。
    pub(super) fn vector_nan_kind(
        &mut self,
        register: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let (exponent, fraction, quiet) = match width {
            Width::Word => (0x7f80_0000, 0x007f_ffff, 0x0040_0000),
            Width::Double => (
                0x7ff0_0000_0000_0000,
                0x000f_ffff_ffff_ffff,
                0x0008_0000_0000_0000,
            ),
            _ => return Err(CompileError::Unsupported("scalar NaN width")),
        };
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64; fmov w17, S(register)),
            Width::Double => dynasm!(self.code; .arch aarch64; fmov x17, D(register)),
            _ => unreachable!("validated scalar width"),
        }
        self.constant(23, exponent);
        dynasm!(self.code; .arch aarch64;
            and x18, x17, x23;
            cmp x18, x23;
            cset w18, eq
        );
        self.constant(23, fraction);
        dynasm!(self.code; .arch aarch64;
            and x23, x17, x23;
            cmp x23, 0;
            cset w23, ne;
            and x18, x18, x23
        );
        self.constant(23, quiet);
        dynasm!(self.code; .arch aarch64;
            and x23, x17, x23;
            cmp x23, 0;
            cset w23, eq;
            and x23, x23, x18
        );
        Ok(())
    }

    /// x16 的 bit0 是待提交 IE；IM 未屏蔽时必须在任何架构结果前故障。
    pub(super) fn vector_fp_invalid(&mut self, instruction: &Instruction) {
        self.vector_fp_exception(instruction, 0, ExitKind::X64InvalidOperation);
    }

    pub(super) fn vector_fp_inexact(&mut self, instruction: &Instruction) {
        self.vector_fp_exception(instruction, 5, ExitKind::X64InexactResult);
    }

    fn vector_fp_exception(&mut self, instruction: &Instruction, bit: u8, kind: ExitKind) {
        self.load64(23, Frame::MXCSR);
        self.constant(18, 1_u64 << bit);
        dynasm!(self.code; .arch aarch64;
            mvn x17, x23;
            lsr x17, x17, 7;
            and x17, x17, x16;
            and x17, x17, x18
        );
        let fault = self.x64_fault_label(instruction, kind);
        self.zero_condition(17, false, true, fault);
    }

    /// v20 的 lane 全一时，该 lane 的所有输入都不是 NaN。
    pub(super) fn vector_fp_nan_inputs(
        &mut self,
        left: u8,
        right: Option<u8>,
        width: Width,
    ) -> Result<(), CompileError> {
        let compare = match width {
            Width::Word => 0x4e20_e400,
            Width::Double => 0x4e60_e400,
            _ => return Err(CompileError::Unsupported("FP NaN input width")),
        };
        self.vector_three_registers(compare, 20, left, left);
        if let Some(right) = right {
            self.vector_three_registers(compare, 21, right, right);
            self.vector_three_registers(0x4e20_1c00, 20, 20, 21);
        }
        Ok(())
    }

    pub(super) fn vector_fp_nan_pair_inputs(
        &mut self,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let compare = match width {
            Width::Word => 0x4e20_e400,
            Width::Double => 0x4e60_e400,
            _ => return Err(CompileError::Unsupported("FP pair NaN input width")),
        };
        self.vector_three_registers(compare, 20, left, left);
        self.vector_three_registers(compare, 21, right, right);
        if width == Width::Word {
            self.vector_three_registers(0x6ea0_ac00, 20, 20, 21);
        } else {
            self.vector_three_registers(0x6e00_4000, 22, 20, 20);
            self.vector_three_registers(0x4e20_1c00, 20, 20, 22);
            self.vector_three_registers(0x6e00_4000, 22, 21, 21);
            self.vector_three_registers(0x4e20_1c00, 21, 21, 22);
            self.vector_insert(20, 1, 21, 1, 3);
        }
        Ok(())
    }

    pub(super) fn vector_fp_indefinite(
        &mut self,
        result: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let (compare, shift) = match width {
            Width::Word => (0x4e20_e400, 0x4f3f_5400),
            Width::Double => (0x4e60_e400, 0x4f7f_5400),
            _ => return Err(CompileError::Unsupported("FP indefinite width")),
        };
        self.vector_three_registers(compare, 21, result, result);
        self.vector_three_registers(0x4e60_1c00, 21, 20, 21);
        self.vector_two_registers(shift, 21, 21);
        self.vector_three_registers(0x4ea0_1c00, result, result, 21);
        Ok(())
    }

    /// 精确路径的入口：按 MXCSR.RC 设 FPCR，清掉 FPSR 的累计异常位，此后 FPSR
    /// 只含本条指令的标志。
    pub(super) fn vector_fp_environment(&mut self) {
        self.load64(23, Frame::MXCSR);
        self.code.push_u32(0xd53b_4411);
        dynasm!(self.code; .arch aarch64;
            ubfx x18, x23, 13, 1;
            ubfx x24, x23, 14, 1;
            bfi x17, x18, 23, 1;
            bfi x17, x24, 22, 1
        );
        self.code.push_u32(0xd51b_4411);
        self.code.push_u32(0xd53b_4431);
        self.vector_fp_clear_status();
    }

    /// 只清 FPSR 的累计异常位（IOC/DZC/OFC/UFC/IXC/IDC），QC 等其余位保持。
    /// x17 须是当前 FPSR；只用 x17/x18。
    fn vector_fp_clear_status(&mut self) {
        self.constant(18, 0xbf);
        dynasm!(self.code; .arch aarch64; bic x17, x17, x18);
        self.code.push_u32(0xd51b_4431);
    }

    /// x16 是刚写入 Frame.mxcsr 的新值：FPCR 的 RMode/FZ 跟随它。快速 SSE 路径
    /// 直接按 FPCR 舍入，因此 x64 执行期间 FPCR 与 MXCSR 始终一致。只用 x17/x18。
    pub(in crate::backend) fn x64_mxcsr_apply(&mut self) {
        self.code.push_u32(0xd53b_4411);
        dynasm!(self.code; .arch aarch64;
            ubfx x18, x16, 13, 1;
            bfi x17, x18, 23, 1;
            ubfx x18, x16, 14, 1;
            bfi x17, x18, 22, 1;
            ubfx x18, x16, 15, 1;
            bfi x17, x18, 24, 1
        );
        self.code.push_u32(0xd51b_4411);
    }

    /// 把本次原生累计位映射为 x16 的 MXCSR IE/DE/ZE/OE/UE/PE。
    pub(super) fn vector_fp_status(&mut self) {
        self.code.push_u32(0xd53b_4431);
        dynasm!(self.code; .arch aarch64;
            and x16, x17, 1;
            and x18, x17, 0x1e;
            orr x16, x16, x18, lsl 1;
            and x18, x17, 0x80;
            orr x16, x16, x18, lsr 6
        );
    }

    pub(super) fn vector_fp_faults(&mut self, instruction: &Instruction) {
        self.vector_fp_invalid(instruction);
        self.vector_fp_exception(instruction, 2, ExitKind::X64DivideByZero);
        self.vector_fp_exception(instruction, 3, ExitKind::X64Overflow);
        self.vector_fp_exception(instruction, 4, ExitKind::X64Underflow);
        self.vector_fp_inexact(instruction);
        self.vector_fp_exception(instruction, 1, ExitKind::X64DenormalOperand);
    }

    pub(super) fn vector_fp_status_commit(&mut self) {
        self.load64(23, Frame::MXCSR);
        dynasm!(self.code; .arch aarch64; orr x23, x23, x16);
        self.store64(23, Frame::MXCSR);
    }
}
