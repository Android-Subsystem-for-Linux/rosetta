//! UCOMI/COMI 与 CMPSS/CMPSD 的标量比较、掩码和 MXCSR 提交。
#![expect(
    clippy::too_many_arguments,
    reason = "发射入口直接接收 IR 的独立操作数，新增包装只会复制字段而没有实际职责"
)]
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
                let Some(access) = self.vector_access(instruction, address, bytes, aligned)? else {
                    return Ok(());
                };
                let width = match width {
                    Width::Word => SimdWidth::Word,
                    Width::Double => SimdWidth::Double,
                    _ => return Err(CompileError::Unsupported("scalar comparison width")),
                };
                self.vector_load(instruction, width, access);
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
                complete_vector: Some(Box::new(completion)),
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

    /// 融合标量浮点比较：只发射原生 FCMP 设置 NZCV，不写 Frame.flags 或延迟记录。
    /// 返回 `false` 表示常数非规范地址已发射 `#GP`，不建立融合恢复状态。
    pub(in crate::backend) fn x64_fp_compare_nzcv(
        &mut self,
        instruction: &Instruction,
    ) -> Result<bool, CompileError> {
        let (Operation::Vector(VectorOp::Compare {
            left, right, width, ..
        })
        | Operation::Vex {
            operation: VectorOp::Compare {
                left, right, width, ..
            },
            wide: false,
        }) = instruction.operation
        else {
            unreachable!("validated fused FP compare");
        };
        self.known_flags = None;
        self.vector_index(left)?;
        let right = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                let bytes = width.bits() / 8;
                let Some(access) = self.vector_access(instruction, address, bytes, aligned)? else {
                    return Ok(false);
                };
                let simd_width = match width {
                    Width::Word => SimdWidth::Word,
                    Width::Double => SimdWidth::Double,
                    _ => return Err(CompileError::Unsupported("scalar comparison width")),
                };
                self.vector_load(instruction, simd_width, access);
                16
            }
        };
        match width {
            Width::Word => dynasm!(self.code; .arch aarch64; fcmp S(left), S(right)),
            Width::Double => dynasm!(self.code; .arch aarch64; fcmp D(left), D(right)),
            _ => return Err(CompileError::Unsupported("scalar comparison width")),
        }
        self.known_flags = Some(KnownFlags::FpCompare);
        Ok(true)
    }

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
        let right_reg = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                if self.x64_fast_nan {
                    register
                } else {
                    self.vector_move(19, register, SimdWidth::Quad)?;
                    19
                }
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
                if self.x64_fast_nan {
                    16
                } else {
                    self.vector_move(19, 16, SimdWidth::Quad)?;
                    19
                }
            }
        };
        self.vector_index(destination)?;
        self.vector_index(left)?;
        if self.x64_fast_nan {
            return self.vector_predicate_native(
                instruction,
                kind,
                destination,
                left,
                right_reg,
                memory,
                width,
                scalar,
            );
        }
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
        self.vector_fp_checkpoint(
            instruction,
            memory,
            VectorCompletion::FpResult {
                destination,
                source: 20,
                status: Location::Hardware(16),
            },
        );
        self.vector_fp_status_commit();
        self.vector_move(destination, 20, SimdWidth::Quad)
    }

    /// CMPSS/CMPSD/CMPPS/CMPPD 快速路径：直接用 NEON 向量或标量 FCMEQ/FCMGT/FCMGE
    /// 生成全 1/全 0 掩码，覆盖全部 16 种谓词真值表（含无序 NaN），不提交 MXCSR。
    fn vector_predicate_native(
        &mut self,
        instruction: &Instruction,
        kind: VectorPredicate,
        destination: u8,
        left: u8,
        right: u8,
        memory: bool,
        width: Width,
        scalar: bool,
    ) -> Result<(), CompileError> {
        let single_direct = !scalar && !memory && matches!(kind.categories(), 1 | 2 | 3 | 4 | 6);
        let out = if single_direct { destination } else { 17 };
        self.vector_predicate_mask_native(kind.categories(), out, left, right, width, scalar);
        if single_direct {
            self.vector_fp_commit(instruction);
            return Ok(());
        }
        self.vector_fp_finish_native(
            instruction,
            destination,
            out,
            memory,
            width,
            scalar.then_some(left),
        )
    }

    fn vector_predicate_mask_native(
        &mut self,
        categories: u8,
        out: u8,
        left: u8,
        right: u8,
        width: Width,
        scalar: bool,
    ) {
        let bit28 = u32::from(scalar) << 28;
        let (eq, gt, ge) = match width {
            Width::Word => (
                0x4e20_e400 | bit28,
                0x6ea0_e400 | bit28,
                0x6e20_e400 | bit28,
            ),
            Width::Double => (
                0x4e60_e400 | bit28,
                0x6ee0_e400 | bit28,
                0x6e60_e400 | bit28,
            ),
            _ => unreachable!("validated predicate width"),
        };
        let mut invert = false;
        match categories {
            0 => self.vector_zero(u32::from(out)),
            1 | 14 => {
                self.vector_three_registers(gt, out, right, left);
                invert = categories == 14;
            }
            2 | 13 => {
                self.vector_three_registers(eq, out, left, right);
                invert = categories == 13;
            }
            3 | 12 => {
                self.vector_three_registers(ge, out, right, left);
                invert = categories == 12;
            }
            4 | 11 => {
                self.vector_three_registers(gt, out, left, right);
                invert = categories == 11;
            }
            5 | 10 => {
                self.vector_three_registers(gt, out, right, left);
                self.vector_three_registers(gt, 18, left, right);
                self.vector_three_registers(0x4ea0_1c00, out, out, 18);
                invert = categories == 10;
            }
            6 | 9 => {
                self.vector_three_registers(ge, out, left, right);
                invert = categories == 9;
            }
            7 | 8 => {
                self.vector_three_registers(eq, out, left, left);
                self.vector_three_registers(eq, 18, right, right);
                self.vector_three_registers(0x4e20_1c00, out, out, 18);
                invert = categories == 8;
            }
            15 => self.vector_three_registers(0x6ea0_8c00, out, out, out),
            _ => unreachable!("validated predicate categories"),
        }
        if invert {
            self.vector_two_registers(0x6e20_5800, out, out);
        }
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
        // FCMP 的四种结果各对应一组 ZF/PF/CF：小于 N（CF），等于 Z（ZF），无序 V
        // （ZF|PF|CF），大于全 0；OF/SF/AF 清零。
        dynasm!(self.code; .arch aarch64;
            bic x23, x23, x17;
            cset w16, mi;
            mov w17, 0x40;
            csel w16, w17, w16, eq;
            mov w17, 0x45;
            csel w16, w17, w16, vs;
            orr x23, x23, x16
        );
        self.store64(23, Frame::FLAGS);
        // 类型字为零即已物化，其余三个字无意义；Frame.deferred 由下一条需要它的指令
        // 按 x64_deferred_dirty 写回。
        dynasm!(self.code; .arch aarch64; mov x22, xzr);
        self.x64_deferred_dirty = true;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        // RFLAGS 已提交、延迟记录已清零，NZCV 仍是 FCMP 的结果。
        self.known_flags = Some(KnownFlags::FpCompare);
    }
}
