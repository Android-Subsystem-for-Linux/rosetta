//! 标量浮点转换与比较共用的 NaN 分类和 MXCSR 状态提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::{backend::ActivePoint, recovery::Location, state::Frame};
use dynasmrt::{DynamicLabel, DynasmLabelApi};

/// 标量 MIN/MAX 有 NaN 输入时的冷路径。`select` 是热路径比较之前的恢复区间，
/// `commit` 是完成记录之后的区间；冷路径在两者中分别重做选择与提交 MXCSR。
pub(in crate::backend) struct MinmaxNan {
    entry: DynamicLabel,
    join: DynamicLabel,
    instruction: Instruction,
    minimum: bool,
    width: Width,
    select: ActivePoint,
    commit: ActivePoint,
}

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
        let fast =
            self.x64_fast_nan && (to == Width::Double || self.x64_fast_round.float_to_integer());
        let width = if from == Width::Word {
            SimdWidth::Word
        } else {
            SimdWidth::Double
        };
        let input = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                if fast {
                    register
                } else {
                    self.vector_move(16, register, width)?;
                    16
                }
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) =
                    self.vector_access(instruction, address, from.bits() / 8, aligned)?
                else {
                    return Ok(());
                };
                self.vector_load(instruction, width, access);
                16
            }
        };
        if fast {
            return self.vector_convert_native(instruction, destination, left, input, memory, to);
        }
        self.vector_convert_precise(instruction, destination, left, memory, from, to)
    }

    /// 同 Box64 默认：FCVT 按跟随 MXCSR 的 FPCR 舍入并保留 NaN payload，
    /// 异常只累计在 FPSR，不提交 MXCSR。
    fn vector_convert_native(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        source: u8,
        memory: bool,
        to: Width,
    ) -> Result<(), CompileError> {
        if to == Width::Double {
            dynasm!(self.code; .arch aarch64; fcvt d17, S(source));
        } else {
            dynasm!(self.code; .arch aarch64; fcvt s17, D(source));
        }
        self.vector_fp_finish_native(instruction, destination, 17, memory, to, Some(left))
    }

    fn vector_convert_precise(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        memory: bool,
        from: Width,
        to: Width,
    ) -> Result<(), CompileError> {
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
            self.vector_fp_checkpoint(instruction, memory, completion);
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
        match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(16, register, scalar)?;
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) =
                    self.vector_access(instruction, address, width.bits() / 8, aligned)?
                else {
                    return Ok(());
                };
                self.vector_load(instruction, scalar, access);
            }
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        self.vector_move(17, left, scalar)?;
        // 两个输入都有序时 FCMP/FCSEL 就是 x86 的选择，也不产生异常，IE 为零。NaN 的
        // 分类、未屏蔽 IE 与 SNaN 静默在产物末尾的冷路径里完成后回到 join。
        let entry = self.code.new_dynamic_label();
        let join = self.code.new_dynamic_label();
        let select = self.active_point();
        self.vector_minmax_compare(width);
        dynasm!(self.code; .arch aarch64; b.vs =>entry);
        self.vector_minmax_select(width, minimum);
        dynasm!(self.code; .arch aarch64; mov x16, xzr);
        self.vector_capture(
            instruction,
            VectorCompletion::ScalarResult {
                destination,
                left,
                source: 17,
                width,
                invalid: Location::Hardware(16),
            },
        );
        self.minmax_nans.push(MinmaxNan {
            entry,
            join,
            instruction: instruction.clone(),
            minimum,
            width,
            select,
            commit: self.active_point(),
        });
        self.code.dynamic_label(join);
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

    fn vector_minmax_compare(&mut self, width: Width) {
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64; fcmp s17, s16),
            Width::Double => dynasm!(self.code; .arch aarch64; fcmp d17, d16),
            _ => unreachable!("validated MIN/MAX width"),
        }
    }

    /// 无序时 GT/MI 都不成立，选第二源 v16，同 x86。
    fn vector_minmax_select(&mut self, width: Width, minimum: bool) {
        match (width, minimum) {
            (Width::Word, true) => dynasm!(self.code; .arch aarch64; fcsel s17, s17, s16, mi),
            (Width::Word, false) => dynasm!(self.code; .arch aarch64; fcsel s17, s17, s16, gt),
            (Width::Double, true) => dynasm!(self.code; .arch aarch64; fcsel d17, d17, d16, mi),
            (Width::Double, false) => dynasm!(self.code; .arch aarch64; fcsel d17, d17, d16, gt),
            _ => unreachable!("validated MIN/MAX width"),
        }
    }

    /// 冷路径恢复热路径的两个区间：比较之前与提交完成记录之后。
    pub(in crate::backend) fn finish_minmax_nans(&mut self) -> Result<(), CompileError> {
        for path in std::mem::take(&mut self.minmax_nans) {
            self.restore_point(path.select);
            self.code.dynamic_label(path.entry);
            self.vector_nan_kind(17, path.width)?;
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.vector_nan_kind(16, path.width)?;
            dynasm!(self.code; .arch aarch64;
                mov x24, x23;
                orr x16, x16, x24
            );
            self.vector_fp_invalid(&path.instruction);
            self.vector_minmax_compare(path.width);
            self.vector_minmax_select(path.width, path.minimum);
            // 第二源是 SNaN 时结果是它的静默形式。
            self.constant(
                25,
                if path.width == Width::Word {
                    0x0040_0000
                } else {
                    0x0008_0000_0000_0000
                },
            );
            dynasm!(self.code; .arch aarch64; mul x24, x24, x25);
            match path.width {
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
            self.restore_point(path.commit);
            self.vector_fp_status_commit();
            dynasm!(self.code; .arch aarch64; b =>path.join);
        }
        Ok(())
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

    pub(super) fn vector_fp_commit(&mut self, instruction: &Instruction) {
        if !self.vector_state.wide {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
    }

    pub(super) fn vector_fp_finish_native(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        result: u8,
        memory: bool,
        width: Width,
        scalar_left: Option<u8>,
    ) -> Result<(), CompileError> {
        let Some(left) = scalar_left else {
            if memory {
                self.vector_capture(
                    instruction,
                    VectorCompletion::FpResult {
                        destination,
                        source: result,
                        status: Location::Constant(0),
                    },
                );
            }
            self.vector_move(destination, result, SimdWidth::Quad)?;
            self.vector_fp_commit(instruction);
            return Ok(());
        };
        // VEX 三操作数先把左源复制到目的，此后目的已改，同样从结果寄存器完成。
        if memory || destination != left {
            self.vector_capture(
                instruction,
                VectorCompletion::ScalarResult {
                    destination,
                    left,
                    source: result,
                    width,
                    invalid: Location::Constant(0),
                },
            );
            self.vector_move(destination, left, SimdWidth::Quad)?;
        }
        self.vector_insert(
            destination,
            0,
            result,
            0,
            if width == Width::Word { 2 } else { 3 },
        );
        self.vector_fp_commit(instruction);
        Ok(())
    }

    pub(super) fn vector_fp_checkpoint(
        &mut self,
        instruction: &Instruction,
        memory: bool,
        completion: VectorCompletion,
    ) {
        if memory {
            self.vector_capture(instruction, completion);
        } else {
            let layout = self.layout(Layout {
                complete_vector: Some(Box::new(completion)),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        }
    }

    pub(super) fn vector_fp_status_commit(&mut self) {
        self.load64(23, Frame::MXCSR);
        dynasm!(self.code; .arch aarch64; orr x23, x23, x16);
        self.store64(23, Frame::MXCSR);
    }
}
