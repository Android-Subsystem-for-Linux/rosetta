//! ROUNDSS/SD/PS/PD：按立即数或 MXCSR 模式舍入，快速路径与精确路径。
#![expect(
    clippy::too_many_arguments,
    reason = "发射入口直接接收 IR 的独立操作数，新增包装只会复制字段而没有实际职责"
)]
use super::*;
use crate::{recovery::Location, state::Frame};
use dynasmrt::DynasmLabelApi;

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
                let Some(access) = self.vector_access(instruction, address, bytes, aligned)? else {
                    return Ok(());
                };
                self.vector_load(
                    instruction,
                    if scalar {
                        scalar_width
                    } else {
                        SimdWidth::Quad
                    },
                    access,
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
                complete_vector: Some(Box::new(completion)),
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
}
