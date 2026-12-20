//! ROUNDSS/SD/PS/PD：按立即数或 MXCSR 模式舍入，快速路径与精确路径。
#![expect(
    clippy::too_many_arguments,
    reason = "发射入口直接接收 IR 的独立操作数，新增包装只会复制字段而没有实际职责"
)]
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::recovery::Location;

impl Compiler {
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
        let load_width = if !scalar {
            SimdWidth::Quad
        } else if width == Width::Word {
            SimdWidth::Word
        } else {
            SimdWidth::Double
        };
        let Some(native) = self.load_vector_source(instruction, source, load_width, true)? else {
            return Ok(());
        };
        if native != 16 {
            self.vector_move(16, native, load_width)?;
        }
        let final_pass = !self.vector_state.wide || self.vector_state.upper_pass;
        let fast = self.x64_fast_round.float_to_integer();
        if fast {
            // 同 Box64：FRINT 的取整结果、SNaN quiet 化与 NaN payload 都与 x86 一致；
            // MXCSR 模式由 FPCR 跟随（FRINTI），异常标志只累计在 FPSR。
            if control & 4 == 0 {
                self.vector_round_word(control & 3, scalar, width);
            } else {
                self.vector_two_registers(Self::vector_round_current(scalar, width), 17, 16);
            }
            if scalar && destination == left {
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
            if self.vector_state.wide && self.vector_state.upper_pass {
                // vector_upper_finish 会把 x16 并入 MXCSR；快速路径不提交标志。
                dynasm!(self.code; .arch aarch64; mov x16, xzr);
            }
        } else {
            self.vector_round_words(control, scalar, width);
            self.vector_round_status(control, scalar, width)?;
            if self.vector_state.upper_pass {
                dynasm!(self.code; .arch aarch64; orr x16, x16, x26);
            }
        }
        let result = if scalar {
            self.vector_move(18, left, SimdWidth::Quad)?;
            self.vector_insert(18, 0, 17, 0, if width == Width::Word { 2 } else { 3 });
            18
        } else {
            17
        };
        if !fast {
            if final_pass {
                self.vector_fp_invalid(instruction);
                self.vector_fp_inexact(instruction);
                self.vector_fp_checkpoint(
                    instruction,
                    VectorCompletion::FpResult {
                        destination,
                        source: result,
                        status: Location::Hardware(16),
                    },
                );
                if !self.vector_state.wide {
                    self.vector_fp_status_commit();
                }
            } else {
                dynasm!(self.code; .arch aarch64; mov x26, x16);
            }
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
        self.vector_mxcsr_round(|compiler, mode| compiler.vector_round_word(mode, scalar, width));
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

    fn vector_round_status(
        &mut self,
        control: u8,
        scalar: bool,
        width: Width,
    ) -> Result<(), CompileError> {
        let lanes = if scalar { 1 } else { 16 / (width.bits() / 8) };
        let size = if width == Width::Word { 2 } else { 3 };
        let suppress_inexact = control & 8 != 0;
        dynasm!(self.code; .arch aarch64; mov x16, xzr);
        for lane in 0..lanes {
            let (source, rounded) = if lane == 0 {
                (16, 17)
            } else {
                self.vector_insert(18, 0, 16, lane, size);
                if !suppress_inexact {
                    self.vector_insert(19, 0, 17, lane, size);
                }
                (18, 19)
            };
            self.vector_nan_kind(source, width)?;
            if suppress_inexact {
                dynasm!(self.code; .arch aarch64; orr x16, x16, x23);
                continue;
            }
            dynasm!(self.code; .arch aarch64; mov x24, x18; mov x25, x23);
            match width {
                Width::Word => dynasm!(self.code; .arch aarch64;
                    fmov w17, S(source);
                    fmov w18, S(rounded);
                    cmp w17, w18
                ),
                Width::Double => dynasm!(self.code; .arch aarch64;
                    fmov x17, D(source);
                    fmov x18, D(rounded);
                    cmp x17, x18
                ),
                _ => unreachable!("validated FP round width"),
            }
            dynasm!(self.code; .arch aarch64;
                cset w17, ne;
                bic x17, x17, x24;
                orr x16, x16, x25;
                orr x16, x16, x17, lsl 5
            );
        }
        Ok(())
    }
}
