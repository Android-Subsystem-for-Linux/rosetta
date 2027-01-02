//! 各访存族共享的有效地址编码；对齐证明和成功提交各自归属子模块。

mod address;
mod alignment;
mod atomic;
mod commit;
mod exclusive;
mod fault;
mod pair;
mod rmw;
mod simd;
mod soft_mmu;
mod structure;
mod transfer;
mod tso;

pub(crate) use soft_mmu::collect_block_sp_access_pcs;
pub(in crate::backend) use soft_mmu::{
    A64ExclusiveSoftMmu, CrossPrepare, OwnedSoftMmuMode, SoftMmuAccess, SoftMmuCrossStub,
    SoftMmuFastPath, SoftMmuState,
};
pub(in crate::backend) use tso::{
    DMB_ISH, DMB_ISHLD, X64LoadOrder, X64SimdOrder, X64StoreOrder, encode_ldapr, encode_ldapur,
    encode_simd_ldapur, encode_simd_stlur, encode_stlr, encode_stlur,
};

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
};
use address::{
    MEM_POST_INDEX, MEM_PRE_INDEX, PAIR_POST_INDEX, PAIR_PRE_INDEX, PAIR_SIGNED_OFFSET,
    displacement_fields, mem_imm9_fields, mem_reg_fields, mem_uimm12_fields, pair_fields,
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddressMode {
    General,
    UnscaledImm9,
    BaseOnly,
}

struct MemoryOperand {
    /// 已编码的寻址模式；Rt、size 与 opc 由实际访存补入。
    fields: u32,
    /// `AddressMode::UnscaledImm9` 时编码给 `LDAPUR`/`STLUR` 的 9 位有符号偏移（`-256..=255`）。
    simm9: i32,
    writeback: Option<Register>,
    /// 真实 Rn 是否仍为 B + 原逻辑基址；合成完整有效地址后不成立。
    original_base: bool,
    /// 真正留在访存编码中的逻辑索引；保留其原生 abort 别名约束。
    native_index: Option<Register>,
    /// guest 基址寄存器本身是访存的 Rm（`[X27, Xn]`），故障时原值仍在硬件中。
    native_base: bool,
    /// 访存前已推进的普通 GPR 基址及其原值的位置，访存完成前（含故障）有效。
    advanced: Option<Binding>,
    /// 后索引：访存完成后才把逻辑基址（及其硬件寄存器）推进 delta。
    advance_after: Option<(Register, u8, i16)>,
    /// A64 硬件基址寄存器号且本次访存使 x16 == B + Xhw（新建或复用）。
    cached_base: Option<u8>,
}

impl Compiler {
    /// 访存指令本身的恢复布局：调用方的故障绑定加上已推进基址的原值。
    fn access_layout(&mut self, mut bindings: Vec<Binding>, operand: &MemoryOperand) -> u32 {
        bindings.extend(operand.pending_bindings());
        if bindings.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings,
                ..Layout::default()
            })
        }
    }
}

impl MemoryOperand {
    /// 访存编码即全部效果：没有待提交的写回或推进中的基址。
    fn direct(fields: u32) -> Self {
        Self {
            fields,
            simm9: 0,
            writeback: None,
            original_base: true,
            native_index: None,
            native_base: false,
            advanced: None,
            advance_after: None,
            cached_base: None,
        }
    }

    /// 访存编码中的 Rn 字段：x16 中的映射地址，或 A64 硬件 SP。
    fn base_field(&self) -> u32 {
        self.fields & (31 << 5)
    }

    /// 访存编码中的基址寄存器号 `Rn`（0..=31）。
    fn rn(&self) -> u8 {
        ((self.fields >> 5) & 31) as u8
    }

    /// 访存完成以前（含同步故障）基址的恢复绑定。
    fn pending_bindings(&self) -> impl Iterator<Item = Binding> {
        self.advanced.into_iter()
    }

    /// 访存刚完成、基址尚未提交时的恢复绑定。
    fn committed_bindings(&self) -> impl Iterator<Item = Binding> {
        let writeback = self.writeback.map(|register| Binding {
            register,
            location: Location::GuestAddress(16),
        });
        let advance = self
            .advance_after
            .map(|(register, hardware, delta)| Binding {
                register,
                location: Location::Displaced {
                    hardware,
                    delta: i64::from(delta),
                },
            });
        writeback.into_iter().chain(advance)
    }
}

#[derive(Clone, Copy)]
enum Access {
    Read,
    Write(Value),
    Prefetch,
}

impl Access {
    fn checks_sp(self) -> bool {
        !matches!(self, Self::Prefetch)
    }

    fn index_scratch(self) -> bool {
        match self {
            Self::Write(Value::Register(Register::Gpr(index))) => !Compiler::reserved(index),
            Self::Write(Value::Register(Register::Zero) | Value::Immediate(0))
            | Self::Read
            | Self::Prefetch => true,
            Self::Write(_) => false,
        }
    }
}

impl Compiler {
    fn memory_base(
        &mut self,
        value: Value,
        instruction: &Instruction,
        access: Access,
    ) -> Result<u8, CompileError> {
        let hardware = self.read(value, 16)?;
        if access.checks_sp() {
            self.check_sp(value, hardware, instruction);
        }
        Ok(hardware)
    }

    /// 可安全参与 A64 直线段 x16 基址复用的硬件 GPR（普通未占用 GPR 或驻留别名载体）。
    pub(super) fn ordinary_a64_gpr(&self, register: Register) -> Option<u8> {
        if self.isa != crate::source::Isa::A64 || self.aliases.is_exclusive() {
            return None;
        }
        match (register, self.aliased(register)) {
            (_, Some(super::aliases::Place::Gpr(index))) => Some(index),
            (Register::Gpr(index), None)
                if index < 31 && !Self::reserved(index) && !self.aliases.occupied(index) =>
            {
                Some(index)
            }
            _ => None,
        }
    }

    /// 普通寄存器基址的 Rn：A64 的硬件 SP 就是 B + guest SP，直接作基址并由
    /// 硬件完成 SP 对齐检查；其他值装入 x16 作为映射地址。
    fn register_base(
        &mut self,
        value: Value,
        instruction: &Instruction,
        access: Access,
    ) -> Result<u32, CompileError> {
        if value == Value::Register(Register::Sp) && self.isa == crate::source::Isa::A64 {
            return Ok(31);
        }
        let hardware = self.memory_base(value, instruction, access)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, X(hardware));
        Ok(16)
    }

    /// 普通偏移访存的基址：A64 直线段内同基址直接复用 x16，避免重复窗口加法。
    fn register_base_reusing(
        &mut self,
        value: Value,
        instruction: &Instruction,
        access: Access,
    ) -> Result<(u32, Option<u8>), CompileError> {
        if value == Value::Register(Register::Sp) && self.isa == crate::source::Isa::A64 {
            return Ok((31, self.a64_reuse_base));
        }
        if let Value::Register(register) = value
            && let Some(base) = self.ordinary_a64_gpr(register)
        {
            if self.a64_reuse_base != Some(base) {
                dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
            }
            return Ok((16, Some(base)));
        }
        Ok((self.register_base(value, instruction, access)?, None))
    }

    /// 按 `mode` 合成访存寻址模式：`General` 允许寄存器偏移/缩放立即数，`UnscaledImm9`
    /// 限制为 `[Rn, #simm9]`（供 `LRCPC2`/`LRCPC3`），`BaseOnly` 限制为 `[Rn]`（供 `LDAR`/`LDAPR`/`STLR`）。
    fn mapped_address(
        &mut self,
        address: MemoryAddress,
        bytes: u8,
        instruction: &Instruction,
        access: Access,
        mode: AddressMode,
    ) -> Result<MemoryOperand, CompileError> {
        let general = mode == AddressMode::General;
        let address = match address {
            MemoryAddress::Offset(address) => address,
            MemoryAddress::Indexed {
                base,
                offset,
                mode: index_mode,
            } => {
                if self.isa != crate::source::Isa::A64 || !(-256..=255).contains(&offset) {
                    return Err(CompileError::Unsupported("indexed memory address"));
                }
                let stored =
                    matches!(access, Access::Write(Value::Register(source)) if source == base);
                if let Some(operand) = general
                    .then(|| {
                        self.register_offset_index(instruction, base, offset, index_mode, stored)
                    })
                    .flatten()
                {
                    return Ok(operand);
                }
                let indexed = if index_mode == IndexMode::Pre {
                    MEM_PRE_INDEX
                } else {
                    MEM_POST_INDEX
                };
                let rn = self.register_base(Value::Register(base), instruction, access)?;
                // SP: the native writeback is the commit. Reserved bases: native
                // writeback into x16, committed to the Frame afterwards.
                return Ok(MemoryOperand {
                    writeback: (rn == 16).then_some(base),
                    ..MemoryOperand::direct(mem_imm9_fields(i32::from(offset), indexed, rn))
                });
            }
        };
        if let Some((value, relative)) = address.constant() {
            // 整个有效地址装入 x16（guest PC 派生的随产物重定位），不再逐项加位移。
            if relative {
                self.guest_constant(16, value);
            } else {
                self.rebase_safe = false;
                self.constant(16, value);
            }
            let fields = if general {
                mem_reg_fields(27, 16, Extend::Lsl, false)
            } else {
                dynasm!(self.code; .arch aarch64; add x16, x27, x16);
                mem_uimm12_fields(0, 16)
            };
            return Ok(MemoryOperand {
                original_base: false,
                ..MemoryOperand::direct(fields)
            });
        }
        if general
            && address.address_width == AddressWidth::Bits32
            && address.segment.is_none()
            && address.index.is_none()
            && address.displacement == 0
            && let Value::Register(base) = address.base
            && let Some(index) = self.hardware_register(base)
        {
            return Ok(MemoryOperand {
                native_base: true,
                cached_base: self.a64_reuse_base,
                ..MemoryOperand::direct(mem_reg_fields(27, u32::from(index), Extend::Uxtw, false))
            });
        }
        let plain = address.address_width == AddressWidth::Bits64 && address.segment.is_none();
        let x86_plain = self.isa == crate::source::Isa::X86
            && address.address_width == AddressWidth::Bits32
            && address.segment.is_none();
        let scale = u32::from(bytes);
        if (plain || x86_plain) && address.index.is_none() {
            let direct = match mode {
                AddressMode::General => {
                    displacement_fields(address.displacement, scale).map(|f| (f, 0))
                }
                AddressMode::UnscaledImm9 if (-256..=255).contains(&address.displacement) => {
                    Some((mem_uimm12_fields(0, 0), address.displacement as i32))
                }
                AddressMode::BaseOnly if address.displacement == 0 => {
                    Some((mem_uimm12_fields(0, 0), 0))
                }
                _ => None,
            };
            if let Some((fields, simm9)) = direct {
                // [Xn] 用 [X27, Xhw] 一条指令访存；SP 与未驻留保留寄存器仍按基址映射。
                if plain
                    && general
                    && address.displacement == 0
                    && let Value::Register(base) = address.base
                    && let Some(index) = self.hardware_register(base)
                {
                    return Ok(MemoryOperand {
                        native_base: true,
                        cached_base: self.a64_reuse_base,
                        ..MemoryOperand::direct(mem_reg_fields(
                            27,
                            u32::from(index),
                            Extend::Lsl,
                            false,
                        ))
                    });
                }
                if let Some(shadow) = self
                    .sp_cache_carrier(instruction.pc, address.base)
                    .or_else(|| self.shadow_of(&address))
                {
                    return Ok(MemoryOperand {
                        simm9,
                        cached_base: self.a64_reuse_base,
                        ..MemoryOperand::direct(fields | (u32::from(shadow) << 5))
                    });
                }
                if plain {
                    let (rn, cached_base) = if general {
                        self.register_base_reusing(address.base, instruction, access)?
                    } else {
                        (self.register_base(address.base, instruction, access)?, None)
                    };
                    return Ok(MemoryOperand {
                        simm9,
                        cached_base,
                        ..MemoryOperand::direct(fields | (rn << 5))
                    });
                }
            }
        }
        if general
            && plain
            && address.displacement == 0
            && let Some(index) = address.index
            && (index.shift == 0 || u32::from(index.shift) == scale.trailing_zeros())
            && (access.index_scratch()
                || matches!(index.register, Register::Zero)
                || self.hardware_register(index.register).is_some())
        {
            let (rn, cached_base) = match self
                .sp_cache_carrier(instruction.pc, address.base)
                .or_else(|| self.shadow_of(&address))
            {
                Some(shadow) => (u32::from(shadow), self.a64_reuse_base),
                None => self.register_base_reusing(address.base, instruction, access)?,
            };
            let register = self.read(Value::Register(index.register), 17)?;
            return Ok(MemoryOperand {
                native_index: Some(index.register),
                cached_base,
                ..MemoryOperand::direct(mem_reg_fields(
                    rn,
                    u32::from(register),
                    index.extend,
                    index.shift != 0,
                ))
            });
        }
        if let Some(shadow) = self.shadow_of(&address) {
            // 基址加索引再带位移：索引并入影子，位移并入访存的立即数。
            if general && let Some(fields) = displacement_fields(address.displacement, scale) {
                self.shadow_address(
                    Address {
                        displacement: 0,
                        ..address
                    },
                    shadow,
                )?;
                return Ok(MemoryOperand {
                    original_base: false,
                    ..MemoryOperand::direct(fields | (16 << 5))
                });
            }
            if mode == AddressMode::UnscaledImm9 && (-256..=255).contains(&address.displacement) {
                self.shadow_address(
                    Address {
                        displacement: 0,
                        ..address
                    },
                    shadow,
                )?;
                return Ok(MemoryOperand {
                    original_base: false,
                    simm9: address.displacement as i32,
                    ..MemoryOperand::direct(mem_uimm12_fields(0, 16))
                });
            }
            self.shadow_address(address, shadow)?;
        } else if general
            && address.segment.is_none()
            && matches!(
                address.address_width,
                AddressWidth::Bits64 | AddressWidth::Bits32
            )
        {
            // x16 只合成 guest 有效地址（32 位路径硬件清零高 32 位），窗口基址由 `[X27, X16]` 加上。
            let base = self.memory_base(address.base, instruction, access)?;
            self.address(address, base)?;
            return Ok(MemoryOperand {
                original_base: false,
                ..MemoryOperand::direct(mem_reg_fields(27, 16, Extend::Lsl, false))
            });
        } else {
            let base = self.memory_base(address.base, instruction, access)?;
            self.host_address(address, base)?;
        }
        Ok(MemoryOperand {
            original_base: false,
            ..MemoryOperand::direct(mem_uimm12_fields(0, 16))
        })
    }

    /// 单寄存器访存的普通 GPR 前/后索引改用 `[X27, Xn]` 寄存器偏移：前索引先
    /// 推进 Xn 再访存，后索引访存后再推进，下一次地址只依赖一条 ADD，不等待
    /// 访存写回。推进与访存之间的基址由 `Displaced` 恢复。前索引 store 的源
    /// 等于基址时必须存原值，保留原生写回路径。
    fn register_offset_index(
        &mut self,
        instruction: &Instruction,
        base: Register,
        offset: i16,
        mode: IndexMode,
        stored: bool,
    ) -> Option<MemoryOperand> {
        let index = self.hardware_register(base)?;
        if stored && mode == IndexMode::Pre {
            return None;
        }
        // LDR/STR (register): option=LSL (011), S=0, Rn=X27, Rm=guest base hardware reg.
        let fields = mem_reg_fields(27, u32::from(index), Extend::Lsl, false);
        let cached_base = self
            .a64_reuse_base
            .filter(|&cached| offset == 0 || cached != index);
        if mode == IndexMode::Post {
            return Some(MemoryOperand {
                native_base: true,
                advance_after: (offset != 0).then_some((base, index, offset)),
                cached_base,
                ..MemoryOperand::direct(fields)
            });
        }
        let original = Binding {
            register: base,
            location: Location::Displaced {
                hardware: index,
                delta: -i64::from(offset),
            },
        };
        if offset != 0 {
            // The ADD itself still recovers the untouched base; only the words
            // after it see the advanced register.
            self.code.push_u32(Self::add_immediate(index, offset));
            let layout = self.layout(Layout {
                bindings: vec![original],
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        }
        Some(MemoryOperand {
            native_base: true,
            advanced: (offset != 0).then_some(original),
            cached_base,
            ..MemoryOperand::direct(fields)
        })
    }

    /// 成对访存没有寄存器偏移形式：普通 GPR 的前/后索引先推进基址，再用 x16
    /// 中的原映射地址访存。访存完成前（含同步故障）原基址仍可由 x16 减窗口
    /// 基址恢复。保留寄存器的基址不在硬件 GPR 中，继续使用原生写回与提交。
    fn advance_base(&mut self, instruction: &Instruction, base: Register, offset: i16) -> bool {
        let Some(index) = self.hardware_register(base) else {
            return false;
        };
        if offset == 0 {
            return true;
        }
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: base,
                location: Location::GuestAddress(16),
            }],
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.code.push_u32(Self::add_immediate(index, offset));
        true
    }

    /// `sources` 是成对 store 的数据；与基址重合时保留原生写回的原值语义。
    fn pair_address(
        &mut self,
        address: MemoryAddress,
        bytes: u8,
        instruction: &Instruction,
        sources: &[Register],
    ) -> Result<MemoryOperand, CompileError> {
        let scale = i64::from(bytes);
        let fields = |offset: i64, mode: u32, rn: u32| pair_fields(offset / scale, mode, rn);
        let address = match address {
            MemoryAddress::Indexed { base, offset, mode } => {
                if self.isa != crate::source::Isa::A64
                    || i64::from(offset) % scale != 0
                    || !(-64..=63).contains(&(i64::from(offset) / scale))
                {
                    return Err(CompileError::Unsupported("indexed pair memory address"));
                }
                let indexed = if mode == IndexMode::Pre {
                    PAIR_PRE_INDEX
                } else {
                    PAIR_POST_INDEX
                };
                let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;
                if rn == 31 {
                    return Ok(MemoryOperand::direct(fields(
                        i64::from(offset),
                        indexed,
                        31,
                    )));
                }
                if !sources.contains(&base) && self.advance_base(instruction, base, offset) {
                    let offset = if mode == IndexMode::Pre { offset } else { 0 };
                    return Ok(MemoryOperand {
                        advanced: Some(Binding {
                            register: base,
                            location: Location::GuestAddress(16),
                        }),
                        ..MemoryOperand::direct(fields(i64::from(offset), PAIR_SIGNED_OFFSET, 16))
                    });
                }
                return Ok(MemoryOperand {
                    writeback: Some(base),
                    ..MemoryOperand::direct(fields(i64::from(offset), indexed, 16))
                });
            }
            MemoryAddress::Offset(address) => address,
        };
        if address.address_width == AddressWidth::Bits64
            && address.segment.is_none()
            && address.index.is_none()
            && address.displacement % scale == 0
            && (-64..=63).contains(&(address.displacement / scale))
        {
            let (rn, cached_base) = match self
                .sp_cache_carrier(instruction.pc, address.base)
                .or_else(|| self.shadow_of(&address))
            {
                Some(shadow) => (u32::from(shadow), self.a64_reuse_base),
                None => self.register_base_reusing(address.base, instruction, Access::Read)?,
            };
            return Ok(MemoryOperand {
                cached_base,
                ..MemoryOperand::direct(fields(address.displacement, PAIR_SIGNED_OFFSET, rn))
            });
        }
        let base = self.memory_base(address.base, instruction, Access::Read)?;
        self.host_address(address, base)?;
        Ok(MemoryOperand {
            original_base: false,
            ..MemoryOperand::direct(fields(0, PAIR_SIGNED_OFFSET, 16))
        })
    }
}
