//! Soft-MMU 跨 4 KiB 目标槽位编码与 A64 逻辑有效地址合成。

use super::super::{Access, address::add_sub_imm};
use super::{CompileError, Compiler};
use crate::{backend::aliases::Place, ir::*, soft_mmu::TargetSlot, source::Isa};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

/// 经 `soft_mmu_guest_address` 合成的 guest 有效地址元数据（`x16 == guest_ea`，未改写任何 guest 状态）。
pub(in crate::backend::memory) struct SoftMmuAddr {
    pub(in crate::backend::memory) writeback: Option<(Register, i16, IndexMode)>,
    pub(in crate::backend::memory) base_reg: Option<Register>,
    pub(in crate::backend::memory) index_reg: Option<Register>,
}

impl Compiler {
    pub(in crate::backend) fn soft_mmu_load_slot(
        &self,
        register: Register,
        width: Width,
    ) -> Result<TargetSlot, CompileError> {
        if let Some(place) = self.aliased(register) {
            return Ok(match place {
                Place::Gpr(index) => TargetSlot::HwGpr(index),
                Place::Lane { vector, lane } => TargetSlot::VectorLane { vector, lane },
            });
        }
        match register {
            Register::Zero => Ok(TargetSlot::Zero),
            Register::Sp if self.isa == Isa::A64 => Ok(TargetSlot::Sp),
            Register::HighByte(index @ 0..=3)
                if self.isa.is_x86_family() && width == Width::Byte =>
            {
                Ok(TargetSlot::X64HighByte(index))
            }
            Register::Gpr(index) if index < self.max_gpr() => {
                if self.isa.is_x86_family() && matches!(width, Width::Byte | Width::Half) {
                    Ok(TargetSlot::X64Partial(index))
                } else if Self::reserved(index) {
                    Ok(TargetSlot::FrameGpr(index))
                } else {
                    Ok(TargetSlot::HwGpr(index))
                }
            }
            _ => Err(CompileError::Register),
        }
    }

    pub(in crate::backend) fn soft_mmu_store_slot(
        &self,
        register: Register,
    ) -> Result<TargetSlot, CompileError> {
        if let Some(place) = self.aliased(register) {
            return Ok(match place {
                Place::Gpr(index) => TargetSlot::HwGpr(index),
                Place::Lane { vector, lane } => TargetSlot::VectorLane { vector, lane },
            });
        }
        match register {
            Register::Zero => Ok(TargetSlot::Zero),
            Register::Sp if self.isa == Isa::A64 => Ok(TargetSlot::Sp),
            Register::HighByte(index @ 0..=3) if self.isa.is_x86_family() => {
                Ok(TargetSlot::X64HighByte(index))
            }
            Register::Gpr(index) if index < self.max_gpr() => {
                if Self::reserved(index) {
                    Ok(TargetSlot::FrameGpr(index))
                } else {
                    Ok(TargetSlot::HwGpr(index))
                }
            }
            _ => Err(CompileError::Register),
        }
    }

    pub(in crate::backend) fn soft_mmu_wb_slot(
        &self,
        base: Register,
    ) -> Result<TargetSlot, CompileError> {
        if let Some(place) = self.aliased(base) {
            return Ok(match place {
                Place::Gpr(index) => TargetSlot::HwGpr(index),
                Place::Lane { vector, lane } => TargetSlot::VectorLane { vector, lane },
            });
        }
        match base {
            Register::Sp if self.isa == Isa::A64 => Ok(TargetSlot::Sp),
            Register::Gpr(index) if index < self.max_gpr() => {
                if Self::reserved(index) {
                    Ok(TargetSlot::FrameGpr(index))
                } else {
                    Ok(TargetSlot::HwGpr(index))
                }
            }
            _ => Err(CompileError::Register),
        }
    }

    /// 合成 A64/通用 `MemoryAddress` 的逻辑 `guest_ea` 到 `x16`（不改写任何 guest 寄存器，不加 `x27`）。
    pub(in crate::backend::memory) fn soft_mmu_guest_address(
        &mut self,
        address: MemoryAddress,
        instruction: &Instruction,
        access: Access,
    ) -> Result<SoftMmuAddr, CompileError> {
        match address {
            MemoryAddress::Indexed { base, offset, mode } => {
                if self.isa != Isa::A64 {
                    return Err(CompileError::Unsupported("indexed memory address"));
                }
                let hw = self.memory_base(Value::Register(base), instruction, access)?;
                if mode == IndexMode::Pre && offset != 0 {
                    self.code.push_u32(add_sub_imm(
                        offset < 0,
                        16,
                        u32::from(hw),
                        u32::from(offset.unsigned_abs()),
                        false,
                    ));
                } else if hw != 16 {
                    dynasm!(self.code; .arch aarch64; mov x16, X(hw));
                }
                Ok(SoftMmuAddr {
                    writeback: Some((base, offset, mode)),
                    base_reg: Some(base),
                    index_reg: None,
                })
            }
            MemoryAddress::Offset(address) => {
                let base_reg = match address.base {
                    Value::Register(register) => Some(register),
                    _ => None,
                };
                let index_reg = address.index.map(|index| index.register);
                if let Some((value, relative)) = address.constant() {
                    if relative {
                        self.guest_constant(16, value);
                    } else {
                        self.rebase_safe = false;
                        self.constant(16, value);
                    }
                } else {
                    let base = self.memory_base(address.base, instruction, access)?;
                    self.address(address, base)?;
                }
                Ok(SoftMmuAddr {
                    writeback: None,
                    base_reg,
                    index_reg,
                })
            }
        }
    }
}
