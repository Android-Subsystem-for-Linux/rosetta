//! FMA3 发射器：快路径使用原生 ARM64 FMADD/FNMSUB/FMSUB/FNMADD 与 NEON FMLA/FMLS，
//! 精确路径（`!x64_fast_nan`）走单次调用纯 Rust `HelperId::Fma`。
use super::*;
use crate::helpers::{self, HelperId};

impl Compiler {
    pub(super) fn vector_fma(
        &mut self,
        instruction: &Instruction,
        kind: VectorFmaKind,
        order: VectorFmaOrder,
        destination: u8,
        second: u8,
        third: VectorSource,
        width: Width,
        scalar: bool,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("FMA width"));
        }
        if scalar && matches!(kind, VectorFmaKind::AddSub | VectorFmaKind::SubAdd) {
            return Err(CompileError::Unsupported("scalar FMA addsub/subadd"));
        }
        if !self.x64_fast_nan {
            return self.vector_fma_precise(
                instruction,
                kind,
                order,
                destination,
                second,
                third,
                width,
                scalar,
                false,
            );
        }
        let load_width = match (scalar, width) {
            (true, Width::Word) => SimdWidth::Word,
            (true, Width::Double) => SimdWidth::Double,
            _ => SimdWidth::Quad,
        };
        let Some(third) = self.load_vector_source(instruction, third, load_width, false)? else {
            return Ok(());
        };
        let (a, b, c) = match order {
            VectorFmaOrder::FirstThirdSecond => (destination, third, second),
            VectorFmaOrder::SecondFirstThird => (second, destination, third),
            VectorFmaOrder::SecondThirdFirst => (second, third, destination),
        };
        if scalar {
            self.vector_fma_scalar_native(kind, width, a, b, c);
            return self.vector_fp_finish_native(
                instruction,
                destination,
                17,
                width,
                Some(destination),
            );
        }
        self.vector_fma_packed_native(kind, width, a, b, c)?;
        self.vector_move(destination, 17, SimdWidth::Quad)?;
        self.vector_fp_commit(instruction);
        Ok(())
    }

    /// ARM64 与 x86 FMA3 标量符号精确映射（见 ARMv8 ARM C7.2.104/105/120/121）：
    /// - `VFMADD`  (`+a*b + c`) -> `FMADD  d, a, b, c` (` c + a*b`)
    /// - `VFMSUB`  (`+a*b - c`) -> `FNMSUB d, a, b, c` (`-c + a*b`)
    /// - `VFNMADD` (`-a*b + c`) -> `FMSUB  d, a, b, c` (` c - a*b`)
    /// - `VFNMSUB` (`-a*b - c`) -> `FNMADD d, a, b, c` (`-c - a*b`)
    fn vector_fma_scalar_native(&mut self, kind: VectorFmaKind, width: Width, a: u8, b: u8, c: u8) {
        match (kind, width) {
            (VectorFmaKind::Add, Width::Word) => {
                dynasm!(self.code; .arch aarch64; fmadd s17, S(a), S(b), S(c));
            }
            (VectorFmaKind::Add, Width::Double) => {
                dynasm!(self.code; .arch aarch64; fmadd d17, D(a), D(b), D(c));
            }
            (VectorFmaKind::Sub, Width::Word) => {
                dynasm!(self.code; .arch aarch64; fnmsub s17, S(a), S(b), S(c));
            }
            (VectorFmaKind::Sub, Width::Double) => {
                dynasm!(self.code; .arch aarch64; fnmsub d17, D(a), D(b), D(c));
            }
            (VectorFmaKind::NegAdd, Width::Word) => {
                dynasm!(self.code; .arch aarch64; fmsub s17, S(a), S(b), S(c));
            }
            (VectorFmaKind::NegAdd, Width::Double) => {
                dynasm!(self.code; .arch aarch64; fmsub d17, D(a), D(b), D(c));
            }
            (VectorFmaKind::NegSub, Width::Word) => {
                dynasm!(self.code; .arch aarch64; fnmadd s17, S(a), S(b), S(c));
            }
            (VectorFmaKind::NegSub, Width::Double) => {
                dynasm!(self.code; .arch aarch64; fnmadd d17, D(a), D(b), D(c));
            }
            _ => unreachable!("validated scalar FMA kind/width"),
        }
    }

    fn vector_fma_packed_native(
        &mut self,
        kind: VectorFmaKind,
        width: Width,
        a: u8,
        b: u8,
        c: u8,
    ) -> Result<(), CompileError> {
        match kind {
            VectorFmaKind::Add | VectorFmaKind::NegAdd => {
                self.vector_move(17, c, SimdWidth::Quad)?;
            }
            VectorFmaKind::Sub | VectorFmaKind::NegSub => match width {
                Width::Word => dynasm!(self.code; .arch aarch64; fneg v17.s4, V(c).s4),
                Width::Double => dynasm!(self.code; .arch aarch64; fneg v17.d2, V(c).d2),
                _ => unreachable!(),
            },
            VectorFmaKind::AddSub | VectorFmaKind::SubAdd => {
                let even_neg = kind == VectorFmaKind::AddSub;
                self.vector_fma_flip_sign_mask(18, width, even_neg);
                self.vector_three_registers(0x6e20_1c00, 17, c, 18);
            }
        }
        let subtract_prod = matches!(kind, VectorFmaKind::NegAdd | VectorFmaKind::NegSub);
        match (subtract_prod, width) {
            (false, Width::Word) => {
                dynasm!(self.code; .arch aarch64; fmla v17.s4, V(a).s4, V(b).s4);
            }
            (false, Width::Double) => {
                dynasm!(self.code; .arch aarch64; fmla v17.d2, V(a).d2, V(b).d2);
            }
            (true, Width::Word) => {
                dynasm!(self.code; .arch aarch64; fmls v17.s4, V(a).s4, V(b).s4);
            }
            (true, Width::Double) => {
                dynasm!(self.code; .arch aarch64; fmls v17.d2, V(a).d2, V(b).d2);
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn vector_fma_flip_sign_mask(&mut self, register: u8, width: Width, even_neg: bool) {
        let (low, high) = match (width, even_neg) {
            (Width::Word, true) => (0x0000_0000_8000_0000u64, 0x0000_0000_8000_0000u64),
            (Width::Word, false) => (0x8000_0000_0000_0000u64, 0x8000_0000_0000_0000u64),
            (Width::Double, true) => (0x8000_0000_0000_0000u64, 0u64),
            (Width::Double, false) => (0u64, 0x8000_0000_0000_0000u64),
            _ => unreachable!(),
        };
        self.constant(23, low);
        dynasm!(self.code; .arch aarch64; fmov D(register), x23);
        self.constant(23, high);
        self.vector_insert_general_lane(register, 1, Width::Double, 23);
    }

    /// 精确 FMA3 路径：在单次冷 Helper 调用内完成 128/256 位全部 lane 计算与 `#XM` 分派，
    /// 不经 `VectorState::wide` 双阶段（避免 Helper 破坏 v24..v31）。
    pub(super) fn vector_fma_precise(
        &mut self,
        instruction: &Instruction,
        kind: VectorFmaKind,
        order: VectorFmaOrder,
        destination: u8,
        second: u8,
        third: VectorSource,
        width: Width,
        scalar: bool,
        wide: bool,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(second)?;
        let third_idx = match third {
            VectorSource::Register(reg) => {
                self.vector_index(reg)?;
                reg
            }
            VectorSource::Memory { address, .. } => {
                if wide {
                    if self.x64_constant_fault(instruction, address, 32)? {
                        return Ok(());
                    }
                    let Some(low_access) = self.vector_access(instruction, address, 16, false)?
                    else {
                        return Ok(());
                    };
                    self.vector_load(instruction, SimdWidth::Quad, low_access);
                    self.vector_move(17, 16, SimdWidth::Quad)?;
                    let mut high_addr = address;
                    high_addr.displacement = high_addr.displacement.wrapping_add(16);
                    let Some(high_access) =
                        self.vector_access(instruction, high_addr, 16, false)?
                    else {
                        return Ok(());
                    };
                    self.vector_load(instruction, SimdWidth::Quad, high_access);
                    dynasm!(self.code; .arch aarch64
                        ; fmov x24, d16
                        ; umov x25, v16.d[1]
                    );
                    self.vector_move(16, 17, SimdWidth::Quad)?;
                } else {
                    let load_width = match (scalar, width) {
                        (true, Width::Word) => SimdWidth::Word,
                        (true, Width::Double) => SimdWidth::Double,
                        _ => SimdWidth::Quad,
                    };
                    let Some(access) =
                        self.vector_access(instruction, address, load_width.bytes(), false)?
                    else {
                        return Ok(());
                    };
                    self.vector_load(instruction, load_width, access);
                }
                16
            }
        };
        let args = helpers::fma::encode_args(helpers::fma::FmaArgs {
            kind,
            order,
            destination,
            second,
            third: third_idx,
            double: width == Width::Double,
            scalar,
            wide,
        });
        self.constant(23, args);
        self.emit_fp_helper_call(
            instruction,
            HelperId::Fma,
            Pc::Guest(instruction.next_pc_for(self.isa)),
            0,
        );
        Ok(())
    }
}
