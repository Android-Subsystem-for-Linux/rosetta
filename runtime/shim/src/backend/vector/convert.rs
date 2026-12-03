//! 标量浮点与有符号整数之间的转换：原生快速路径与逐条精确提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::{recovery::Location, state::Frame};
use dynasmrt::DynasmLabelApi;

impl Compiler {
    pub(super) fn vector_from_integer(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        source: Operand,
        from: Width,
        to: Width,
    ) -> Result<(), CompileError> {
        if !matches!(from, Width::Word | Width::Double)
            || !matches!(to, Width::Word | Width::Double)
        {
            return Err(CompileError::Unsupported("integer to FP width"));
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let memory = matches!(source, Operand::Memory(_));
        let native = match source {
            Operand::Value(value) => self.read(value, 25)?,
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, from.bits() / 8)? {
                    return Ok(());
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                if from == Width::Word {
                    dynasm!(self.code; .arch aarch64; ldr w25, [x16]);
                } else {
                    dynasm!(self.code; .arch aarch64; ldr x25, [x16]);
                }
                25
            }
        };
        let fast = self.x64_fast_round.integer_to_float();
        if !fast {
            self.vector_fp_environment();
        }
        let word = match (from, to) {
            (Width::Word, Width::Word) => 0x1e22_0000,
            (Width::Word, Width::Double) => 0x1e62_0000,
            (Width::Double, Width::Word) => 0x9e22_0000,
            (Width::Double, Width::Double) => 0x9e62_0000,
            _ => unreachable!("validated integer to FP width"),
        };
        self.code.push_u32(word | (u32::from(native) << 5) | 17);
        let lane = if to == Width::Word { 2 } else { 3 };
        if fast && destination == left && self.vector_state.legacy() {
            // 同 Box64 默认：SCVTF 按跟随 MXCSR 的 FPCR 舍入，INS 是唯一提交指令。
            self.vector_insert(destination, 0, 17, 0, lane);
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            return Ok(());
        }
        if fast {
            dynasm!(self.code; .arch aarch64; mov x16, xzr);
        } else {
            self.vector_fp_status();
            self.vector_fp_inexact(instruction);
        }
        self.vector_move(18, left, SimdWidth::Quad)?;
        self.vector_insert(18, 0, 17, 0, lane);
        let completion = VectorCompletion::FpResult {
            destination,
            source: 18,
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
        self.vector_move(destination, 18, SimdWidth::Quad)
    }

    pub(super) fn vector_packed_convert(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: VectorSource,
        kind: VectorPackedConvert,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        let memory = matches!(source, VectorSource::Memory { .. });
        let bytes = if matches!(
            kind,
            VectorPackedConvert::DwordsToSingles | VectorPackedConvert::DoublesToSingles
        ) {
            16
        } else {
            8
        };
        let native = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(instruction, address, bytes, aligned)? else {
                    return Ok(());
                };
                self.vector_load(
                    instruction,
                    if bytes == 8 {
                        SimdWidth::Double
                    } else {
                        SimdWidth::Quad
                    },
                    access,
                );
                16
            }
        };
        let final_pass = !self.vector_state.wide || self.vector_state.upper_pass;
        if !self.vector_state.upper_pass {
            self.code.push_u32(0xd53b_4419);
            self.recovery_base.fpcr = Some(Location::Hardware(25));
            self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        if matches!(
            kind,
            VectorPackedConvert::SinglesToDoubles | VectorPackedConvert::DoublesToSingles
        ) {
            dynasm!(self.code; .arch aarch64; mov x24, xzr);
            let (first, width) = if kind == VectorPackedConvert::DoublesToSingles {
                (0, Width::Double)
            } else if self.vector_state.upper_pass && !memory {
                (2, Width::Word)
            } else {
                (0, Width::Word)
            };
            for lane in first..first + 2 {
                self.vector_move(18, native, SimdWidth::Quad)?;
                if lane != 0 {
                    self.vector_ext(18, 18, 18, lane * (width.bits() / 8));
                }
                self.vector_nan_kind(18, width)?;
                dynasm!(self.code; .arch aarch64; orr x24, x24, x23);
            }
            dynasm!(self.code; .arch aarch64; mov x16, x24);
            self.vector_fp_invalid(instruction);
        }
        self.vector_fp_environment();
        if matches!(
            kind,
            VectorPackedConvert::SinglesToDoubles | VectorPackedConvert::DoublesToSingles
        ) {
            dynasm!(self.code; .arch aarch64; mov x24, x16);
        }
        match kind {
            VectorPackedConvert::DwordsToSingles => {
                dynasm!(self.code; .arch aarch64; scvtf V(17).S4, V(native).S4)
            }
            VectorPackedConvert::SinglesToDoubles => {
                if self.vector_state.upper_pass && !memory {
                    dynasm!(self.code; .arch aarch64; fcvtl2 V(17).D2, V(native).S4)
                } else {
                    dynasm!(self.code; .arch aarch64; fcvtl V(17).D2, V(native).S2)
                }
            }
            VectorPackedConvert::DwordsToDoubles => {
                if self.vector_state.upper_pass && !memory {
                    dynasm!(self.code; .arch aarch64; sxtl2 V(17).D2, V(native).S4)
                } else {
                    dynasm!(self.code; .arch aarch64; sxtl V(17).D2, V(native).S2)
                }
                dynasm!(self.code; .arch aarch64; scvtf V(17).D2, V(17).D2)
            }
            VectorPackedConvert::DoublesToSingles => {
                if self.vector_state.upper_pass {
                    dynasm!(self.code; .arch aarch64; fcvtn2 V(17).S4, V(native).D2)
                } else {
                    dynasm!(self.code; .arch aarch64; movi V(17).D2, 0);
                    dynasm!(self.code; .arch aarch64; fcvtn V(17).S2, V(native).D2)
                }
            }
        }
        self.vector_fp_status();
        if matches!(
            kind,
            VectorPackedConvert::SinglesToDoubles | VectorPackedConvert::DoublesToSingles
        ) {
            dynasm!(self.code; .arch aarch64; orr x16, x16, x24);
        }
        if self.vector_state.upper_pass {
            dynasm!(self.code; .arch aarch64; orr x16, x16, x26);
        }
        self.vector_fp_faults(instruction);
        if final_pass {
            if !self.vector_state.wide {
                self.recovery_base.fpcr = None;
                self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
            }
            let completion = VectorCompletion::FpResult {
                destination,
                source: 17,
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
            if !self.vector_state.wide {
                self.vector_fp_status_commit();
            }
        } else {
            dynasm!(self.code; .arch aarch64; mov x26, x16);
        }
        if kind == VectorPackedConvert::DoublesToSingles && self.vector_state.upper_pass {
            self.vector_ext(17, 17, 17, 8);
            self.vector_zero(16);
            self.vector_insert(17, 1, 16, 0, 3);
        }
        self.vector_move(destination, 17, SimdWidth::Quad)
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
                let Some(access) =
                    self.vector_access(instruction, address, from.bits() / 8, aligned)?
                else {
                    return Ok(());
                };
                self.vector_load(instruction, scalar, access);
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
                complete_vector: Some(Box::new(completion)),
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
                let Some(access) = self.vector_access(instruction, address, 16, aligned)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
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
                complete_vector: Some(Box::new(completion)),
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
}
