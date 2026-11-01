//! UCOMI/COMI 与 CMPSS/CMPSD 的标量比较、掩码和 MXCSR 提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::backend::KnownFlags;
use crate::{recovery::Location, state::Frame};

impl Compiler {
    pub(super) fn vector_compare(
        &mut self,
        instruction: &Instruction,
        kind: VectorCompare,
        left: u8,
        right: VectorSource,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "x64 scalar comparison in non-x64 source",
            ));
        }
        self.known_flags = None;
        self.vector_index(left)?;
        let memory = matches!(right, VectorSource::Memory { .. });
        let right = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let bytes = width.bits() / 8;
                if !self.vector_address(instruction, address, bytes, aligned)? {
                    return Ok(());
                }
                let width = match width {
                    Width::Word => SimdWidth::Word,
                    Width::Double => SimdWidth::Double,
                    _ => return Err(CompileError::Unsupported("scalar comparison width")),
                };
                self.vector_load(instruction, width);
                16
            }
        };
        if self.x64_fast_nan {
            // 同 Box64 默认（FASTNAN=1）：UCOMI 与 COMI 都只用 FCMP，不逐条检测
            // SNaN，IE 由原生比较累计在 FPSR，也不交付未屏蔽的 #XM。
            match width {
                Width::Word => dynasm!(self.code; .arch aarch64; fcmp S(left), S(right)),
                Width::Double => dynasm!(self.code; .arch aarch64; fcmp D(left), D(right)),
                _ => return Err(CompileError::Unsupported("scalar comparison width")),
            }
        } else {
            self.vector_compare_invalid(instruction, kind, left, right, width)?;
        }
        let completion = VectorCompletion::Compare {
            kind,
            left,
            right,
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
        if !self.x64_fast_nan {
            self.vector_fp_status_commit();
        }
        self.vector_compare_commit(instruction);
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "发射入口直接接收 IR 的独立操作数，新增包装只会复制字段而没有实际职责"
    )]
    pub(super) fn vector_predicate(
        &mut self,
        instruction: &Instruction,
        kind: VectorPredicate,
        destination: u8,
        left: u8,
        right: VectorSource,
        width: Width,
        scalar: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "x64 scalar predicate in non-x64 source",
            ));
        }
        let scalar_width = match width {
            Width::Word => SimdWidth::Word,
            Width::Double => SimdWidth::Double,
            _ => return Err(CompileError::Unsupported("scalar predicate width")),
        };
        let memory = matches!(right, VectorSource::Memory { .. });
        match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                self.vector_move(19, register, SimdWidth::Quad)?;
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
                self.vector_move(19, 16, SimdWidth::Quad)?;
            }
        }
        self.vector_index(destination)?;
        self.vector_index(left)?;
        self.vector_move(20, left, SimdWidth::Quad)?;
        let lanes = if scalar { 1 } else { 16 / (width.bits() / 8) };
        let size = if width == Width::Word { 2 } else { 3 };
        dynasm!(self.code; .arch aarch64; mov x24, xzr);
        for lane in 0..lanes {
            self.vector_insert(17, 0, left, lane, size);
            self.vector_insert(16, 0, 19, lane, size);
            for register in [17, 16] {
                self.vector_nan_kind(register, width)?;
                if kind.signaling() {
                    dynasm!(self.code; .arch aarch64; orr x24, x24, x18);
                } else {
                    dynasm!(self.code; .arch aarch64; orr x24, x24, x23);
                }
            }
            self.vector_predicate_mask(kind, width);
            self.vector_insert_general_lane(20, lane, width, 25);
        }
        dynasm!(self.code; .arch aarch64; mov x16, x24);
        self.vector_fp_invalid(instruction);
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
        self.vector_fp_status_commit();
        self.vector_move(destination, 20, SimdWidth::Quad)
    }

    fn vector_predicate_mask(&mut self, kind: VectorPredicate, width: Width) {
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64; fcmp s17, s16),
            Width::Double => dynasm!(self.code; .arch aarch64; fcmp d17, d16),
            _ => unreachable!("validated predicate width"),
        }
        match kind.categories() {
            0 => dynasm!(self.code; .arch aarch64; mov x25, xzr),
            1 => dynasm!(self.code; .arch aarch64; cset x25, mi),
            2 => dynasm!(self.code; .arch aarch64; cset x25, eq),
            3 => dynasm!(self.code; .arch aarch64; cset x25, ls),
            4 => dynasm!(self.code; .arch aarch64; cset x25, gt),
            5 => dynasm!(self.code; .arch aarch64;
                cset x25, mi;
                cset x17, gt;
                orr x25, x25, x17
            ),
            6 => dynasm!(self.code; .arch aarch64; cset x25, ge),
            7 => dynasm!(self.code; .arch aarch64; cset x25, vc),
            8 => dynasm!(self.code; .arch aarch64; cset x25, vs),
            9 => dynasm!(self.code; .arch aarch64;
                cset x25, mi;
                cset x17, vs;
                orr x25, x25, x17
            ),
            10 => dynasm!(self.code; .arch aarch64;
                cset x25, eq;
                cset x17, vs;
                orr x25, x25, x17
            ),
            11 => dynasm!(self.code; .arch aarch64; cset x25, le),
            12 => dynasm!(self.code; .arch aarch64; cset x25, hi),
            13 => dynasm!(self.code; .arch aarch64; cset x25, ne),
            14 => dynasm!(self.code; .arch aarch64; cset x25, pl),
            15 => dynasm!(self.code; .arch aarch64; mov x25, 1),
            _ => unreachable!("validated predicate categories"),
        }
        dynasm!(self.code; .arch aarch64; neg x25, x25);
    }

    /// 精确路径：按 x86 规则分类两输入的 NaN（UCOMI 看 SNaN、COMI 看全部 NaN）。
    fn vector_compare_invalid(
        &mut self,
        instruction: &Instruction,
        kind: VectorCompare,
        left: u8,
        right: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        dynasm!(self.code; .arch aarch64; mov x16, xzr);
        for register in [left, right] {
            self.vector_nan_kind(register, width)?;
            if kind == VectorCompare::Ordered {
                dynasm!(self.code; .arch aarch64; orr x16, x16, x18);
            } else {
                dynasm!(self.code; .arch aarch64; orr x16, x16, x23);
            }
        }
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64; fcmp S(left), S(right)),
            Width::Double => dynasm!(self.code; .arch aarch64; fcmp D(left), D(right)),
            _ => return Err(CompileError::Unsupported("scalar comparison width")),
        }
        self.vector_fp_invalid(instruction);
        Ok(())
    }

    fn vector_compare_commit(&mut self, instruction: &Instruction) {
        self.load64(23, Frame::FLAGS);
        self.constant(17, 0x8d5);
        dynasm!(self.code; .arch aarch64;
            bic x23, x23, x17;
            cset w16, vs;
            lsl w17, w16, 6;
            add w17, w17, w16, lsl 2;
            add w17, w17, w16;
            cset w16, mi;
            orr w16, w16, w17;
            cset w17, eq;
            lsl w17, w17, 6;
            orr w16, w16, w17;
            orr x23, x23, x16
        );
        self.store64(23, Frame::FLAGS);
        let deferred = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64;
            stp xzr, xzr, [x28, deferred];
            stp xzr, xzr, [x28, deferred + 16];
            mov x19, xzr;
            mov x20, xzr;
            mov x21, xzr;
            mov x22, xzr
        );
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        // RFLAGS 已提交、延迟记录已清零，NZCV 仍是 FCMP 的结果。
        self.known_flags = Some(KnownFlags::FpCompare);
    }
}
