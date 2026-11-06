//! 有符号整数到标量浮点的转换、舍入与精确提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::recovery::Location;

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
                complete_vector: Some(completion),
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
                if !self.vector_address(instruction, address, bytes, aligned)? {
                    return Ok(());
                }
                self.vector_load(
                    instruction,
                    if bytes == 8 {
                        SimdWidth::Double
                    } else {
                        SimdWidth::Quad
                    },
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
                    complete_vector: Some(completion),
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
}
