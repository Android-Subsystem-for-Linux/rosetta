//! 共享128位向量分派与逐元素发射；标量交互、重排和内存提交按职责组织。
mod arithmetic;
mod compare;
mod convert;
mod crypto;
mod extract;
mod f16c;
mod fma;
mod fp;
mod gather;
mod general;
mod hash;
mod mask_memory;
mod memory;
mod multiply;
mod packed;
mod round;
mod shift;
mod shuffle;
mod sse41;
mod ssse3;
pub(super) mod upper;

pub(in crate::backend) use fp::MinmaxNan;
pub(in crate::backend) use memory::VectorAccess;

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Layout, Pc, VectorCompletion},
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

impl Compiler {
    pub(super) fn vector(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
    ) -> Result<(), CompileError> {
        if !self.isa.is_x86_family() {
            return Err(CompileError::Unsupported(
                "vector operation requires x86/x64 source",
            ));
        }
        let used = operation.used_registers().ok_or(CompileError::Register)?;
        let valid_mask = if self.mmx_pc.is_some() {
            0xffff_00ff
        } else if self.isa == Isa::X86 {
            0x0000_00ff
        } else {
            0x0000_ffff
        };
        if used & !valid_mask != 0 {
            return Err(CompileError::Register);
        }
        match operation {
            VectorOp::Shift {
                kind,
                destination,
                left,
                count,
            } => self.vector_shift(instruction, kind, destination, left, count)?,
            VectorOp::Move {
                destination,
                source,
                width,
            } => self.vector_move(destination, source, width)?,
            VectorOp::PackedConvert {
                destination,
                source,
                kind,
            } => self.vector_packed_convert(instruction, destination, source, kind)?,
            VectorOp::Duplicate {
                destination,
                source,
                kind,
            } => self.vector_duplicate(instruction, destination, source, kind)?,
            VectorOp::Broadcast {
                destination,
                source,
                width,
            } => self.vector_broadcast(instruction, destination, source, width)?,
            operation @ (VectorOp::PermuteWithin { .. }
            | VectorOp::Permute32 { .. }
            | VectorOp::Permute64 { .. }
            | VectorOp::Permute128 { .. }
            | VectorOp::Insert128 { .. }) => self.vector_permutation(instruction, operation)?,
            VectorOp::Extract128 {
                destination,
                source,
                high,
            } => self.vector_extract128(instruction, destination, source, high)?,
            VectorOp::ScalarInsert {
                destination,
                left,
                source,
                width,
            } => {
                let size = match width {
                    Width::Word => 2,
                    Width::Double => 3,
                    _ => return Err(CompileError::Unsupported("scalar vector insert width")),
                };
                if left == destination {
                    self.vector_insert(destination, 0, source, 0, size);
                } else {
                    self.vector_move(17, left, SimdWidth::Quad)?;
                    self.vector_insert(17, 0, source, 0, size);
                    self.vector_move(destination, 17, SimdWidth::Quad)?;
                }
            }
            VectorOp::Convert {
                destination,
                left,
                source,
                from,
                to,
            } => self.vector_convert(instruction, destination, left, source, from, to)?,
            VectorOp::ToInteger {
                destination,
                source,
                from,
                width,
                truncate,
            } => self.vector_to_integer(instruction, destination, source, from, width, truncate)?,
            VectorOp::ToPackedInteger {
                destination,
                source,
                from,
                truncate,
            } => self.vector_to_packed_integer(instruction, destination, source, from, truncate)?,
            VectorOp::FromGeneral {
                destination,
                source,
                width,
            } => {
                self.vector_from_general(destination, source, width)?;
            }
            VectorOp::FromInteger {
                destination,
                left,
                source,
                from,
                to,
            } => self.vector_from_integer(instruction, destination, left, source, from, to)?,
            VectorOp::InsertGeneral {
                destination,
                left,
                source,
                width,
                lane,
            } => self.vector_insert_general(instruction, destination, left, source, width, lane)?,
            VectorOp::ToGeneral {
                destination,
                source,
                width,
            } => {
                self.vector_to_general(instruction, destination, source, width)?;
            }
            VectorOp::ExtractGeneral {
                destination,
                source,
                width,
                lane,
            } => self.vector_extract_general(instruction, destination, source, width, lane)?,
            VectorOp::Mask {
                destination,
                source,
                width,
            } => self.vector_mask(destination, source, width)?,
            VectorOp::Compare {
                kind,
                left,
                right,
                width,
            } => self.vector_compare(instruction, kind, left, right, width)?,
            VectorOp::Predicate {
                kind,
                destination,
                left,
                right,
                width,
                scalar,
            } => {
                self.vector_predicate(instruction, kind, destination, left, right, width, scalar)?
            }
            VectorOp::MinMax {
                minimum,
                destination,
                left,
                right,
                width,
            } => self.vector_minmax(instruction, minimum, destination, left, right, width)?,
            VectorOp::Shuffle {
                kind,
                destination,
                left,
                source,
                control,
            } => self.vector_shuffle(instruction, kind, destination, left, source, control)?,
            VectorOp::MaskMemory {
                direction,
                register,
                mask,
                address,
                width,
            } => self.vector_mask_memory(instruction, direction, register, mask, address, width)?,
            VectorOp::PartialMemory {
                direction,
                register,
                left,
                address,
                high,
            } => {
                self.vector_partial_memory(instruction, direction, register, left, address, high)?
            }
            VectorOp::Unary {
                kind,
                destination,
                source,
            } => self.vector_unary(instruction, kind, destination, source)?,
            VectorOp::FpUnary {
                kind,
                destination,
                left,
                source,
            } => self.vector_fp_unary(instruction, kind, destination, left, source)?,
            VectorOp::Round {
                destination,
                left,
                source,
                width,
                scalar,
                control,
            } => self.vector_round(
                instruction,
                destination,
                left,
                source,
                width,
                scalar,
                control,
            )?,
            VectorOp::InsertLane {
                destination,
                left,
                source,
                destination_high,
                source_high,
            } => {
                if left == destination {
                    self.vector_insert_lane(destination, source, destination_high, source_high);
                } else {
                    self.vector_move(17, left, SimdWidth::Quad)?;
                    self.vector_insert_lane(17, source, destination_high, source_high);
                    self.vector_move(destination, 17, SimdWidth::Quad)?;
                }
            }
            VectorOp::FpBinary {
                kind,
                destination,
                left,
                right,
                width,
                scalar,
            } => {
                self.vector_fp_binary(instruction, kind, destination, left, right, width, scalar)?
            }
            VectorOp::DotProduct {
                destination,
                left,
                right,
                width,
                control,
            } => self.vector_dot_product(instruction, destination, left, right, width, control)?,
            VectorOp::InsertFloat {
                destination,
                left,
                source,
                control,
            } => self.vector_insert_float(instruction, destination, left, source, control)?,
            VectorOp::Fma {
                kind,
                order,
                destination,
                second,
                third,
                width,
                scalar,
            } => self.vector_fma(
                instruction,
                kind,
                order,
                destination,
                second,
                third,
                width,
                scalar,
            )?,
            VectorOp::Select {
                destination,
                left,
                right,
                mask,
                width,
            } => self.vector_select(instruction, destination, left, right, mask, width)?,
            VectorOp::Widen {
                destination,
                source,
                from,
                to,
                signed,
            } => self.vector_widen(instruction, destination, source, from, to, signed)?,
            VectorOp::Test {
                left,
                right,
                sign_width,
            } => self.vector_test(instruction, left, right, sign_width)?,
            VectorOp::Binary {
                kind,
                destination,
                left,
                right,
            } => {
                self.vector_binary(instruction, kind, destination, left, right)?;
            }
            VectorOp::CryptoBinary {
                kind,
                destination,
                left,
                right,
            } => self.vector_crypto_binary(instruction, kind, destination, left, right)?,
            VectorOp::CryptoUnary {
                kind,
                destination,
                source,
            } => self.vector_crypto_unary(instruction, kind, destination, source)?,
            VectorOp::Hash {
                kind,
                destination,
                left,
                right,
                third,
            } => self.vector_hash(instruction, kind, destination, left, right, third)?,
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn vector_index(&self, index: u8) -> Result<u32, CompileError> {
        if self.mmx_pc.is_some() {
            return match index {
                0..=7 => Ok(24 + u32::from(index)),
                16..=31 => Ok(u32::from(index)),
                _ => Err(CompileError::Register),
            };
        }
        let limit = match self.isa {
            Isa::A64 => 32,
            Isa::X64 => 16,
            Isa::X86 => 8,
        };
        if index >= limit {
            return Err(CompileError::Register);
        }
        Ok(u32::from(index))
    }

    pub(in crate::backend) fn vector_move(
        &mut self,
        destination: u8,
        source: u8,
        width: SimdWidth,
    ) -> Result<(), CompileError> {
        let (destination, source) = (u32::from(destination), u32::from(source));
        let word = match width {
            SimdWidth::Quad if destination == source => return Ok(()),
            SimdWidth::Quad => 0x4ea0_1c00 | (source << 16),
            SimdWidth::Double => 0x1e60_4000,
            SimdWidth::Word => 0x1e20_4000,
            _ => return Err(CompileError::Unsupported("vector register move width")),
        };
        self.code.push_u32(word | (source << 5) | destination);
        Ok(())
    }

    pub(super) fn load_vector_source(
        &mut self,
        instruction: &Instruction,
        source: VectorSource,
        width: SimdWidth,
        check_aligned: bool,
    ) -> Result<Option<u8>, CompileError> {
        match source {
            VectorSource::Register(register) => Ok(Some(register)),
            VectorSource::Memory { address, aligned } => {
                let Some(access) = self.vector_access(
                    instruction,
                    address,
                    width.bytes(),
                    aligned && check_aligned,
                )?
                else {
                    return Ok(None);
                };
                self.vector_load(instruction, width, access);
                Ok(Some(16))
            }
        }
    }

    fn vector_binary(
        &mut self,
        instruction: &Instruction,
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
    ) -> Result<(), CompileError> {
        let Some(right) = self.load_vector_source(instruction, right, SimdWidth::Quad, true)?
        else {
            return Ok(());
        };
        self.vector_binary_word(kind, destination, left, right)?;
        Ok(())
    }

    fn vector_binary_word(
        &mut self,
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: u8,
    ) -> Result<(), CompileError> {
        let (left, right) = if kind == VectorBinary::AndNot {
            (right, left)
        } else {
            (left, right)
        };
        let word = match kind {
            VectorBinary::Pack { .. }
            | VectorBinary::Saturating { .. }
            | VectorBinary::RoundedAverage(_)
            | VectorBinary::SumAbsoluteDifference => {
                return self.vector_packed(kind, destination, left, right);
            }
            VectorBinary::ShuffleBytes => {
                if self.mmx_pc.is_some() {
                    self.constant(16, 0x87);
                    self.code.push_u32(0x4e01_0e11);
                } else {
                    self.code.push_u32(0x4f04_e5f1);
                }
                self.vector_three_registers(0x4e20_1c00, 17, right, 17);
                self.vector_three_registers(0x4e00_0000, destination, left, 17);
                return Ok(());
            }
            VectorBinary::Align(control) => {
                self.vector_align(destination, left, right, control);
                return Ok(());
            }
            VectorBinary::MultipleSumAbsoluteDifference(control) => {
                return self.vector_mpsadbw(destination, left, right, control);
            }
            VectorBinary::BlendImmediate { width, control } => {
                return self.vector_blend_immediate(destination, left, right, width, control);
            }
            VectorBinary::LaneMinMax {
                width,
                signed,
                maximum,
            } => {
                return self.vector_lane_minmax(destination, left, right, width, signed, maximum);
            }
            VectorBinary::Horizontal {
                width,
                subtract,
                saturating,
            } => {
                return self.vector_horizontal(
                    destination,
                    left,
                    right,
                    width,
                    subtract,
                    saturating,
                );
            }
            VectorBinary::Sign(width) => return self.vector_sign(destination, left, right, width),
            VectorBinary::Multiply(kind) => {
                return self.vector_multiply(kind, destination, left, right);
            }
            VectorBinary::And => 0x4e20_1c00,
            VectorBinary::AndNot => 0x4e60_1c00,
            VectorBinary::Or => 0x4ea0_1c00,
            VectorBinary::Xor => 0x6e20_1c00,
            VectorBinary::Add(width)
            | VectorBinary::Sub(width)
            | VectorBinary::Equal(width)
            | VectorBinary::GreaterSigned(width)
            | VectorBinary::Interleave { width, .. } => {
                let size = width.bits().trailing_zeros() - 3;
                let opcode = match kind {
                    VectorBinary::Add(_) => 0x4e20_8400,
                    VectorBinary::Sub(_) => 0x6e20_8400,
                    VectorBinary::Equal(_) => 0x6e20_8c00,
                    VectorBinary::GreaterSigned(_) => 0x4e20_3400,
                    VectorBinary::Interleave { high, .. } => {
                        if high {
                            0x4e00_7800
                        } else {
                            0x4e00_3800
                        }
                    }
                    _ => unreachable!("lane operation"),
                };
                opcode | (size << 22)
            }
        };
        self.vector_three_registers(word, destination, left, right);
        Ok(())
    }

    fn vector_three_registers(&mut self, word: u32, destination: u8, left: u8, right: u8) {
        self.code.push_u32(
            word | (u32::from(right) << 16) | (u32::from(left) << 5) | u32::from(destination),
        );
    }

    pub(in crate::backend) fn vector_insert(
        &mut self,
        destination: u8,
        lane: u8,
        source: u8,
        from: u8,
        size: u8,
    ) {
        let imm5 = (1 << size) | (u32::from(lane) << (size + 1));
        let imm4 = u32::from(from) << size;
        self.code.push_u32(
            0x6e00_0400
                | (imm5 << 16)
                | (imm4 << 11)
                | (u32::from(source) << 5)
                | u32::from(destination),
        );
    }
}
