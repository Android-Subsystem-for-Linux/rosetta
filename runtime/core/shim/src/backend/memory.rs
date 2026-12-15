//! 各访存族共享的有效地址编码；对齐证明和成功提交各自归属子模块。

mod alignment;
mod atomic;
mod commit;
mod exclusive;
mod fault;
mod pair;
mod rmw;
mod simd;
mod structure;
mod transfer;

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

struct MemoryOperand {
    /// 已编码的寻址模式；Rt、size 与 opc 由实际访存补入。
    fields: u32,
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

impl Extend {
    fn encoding(self) -> u32 {
        match self {
            Self::Uxtw => 2,
            Self::Lsl => 3,
            Self::Sxtw => 6,
            Self::Sxtx => 7,
        }
    }
}

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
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

    /// x16 = guest 有效地址。
    pub(super) fn address(&mut self, address: Address, base: u8) -> Result<(), CompileError> {
        self.effective_address(address, base, false, 16)
    }

    /// X{result} = guest 有效地址（LEA）：只有最后一条写 result，之前的步骤在 x16。
    /// result 不被打断成只写一半的值。
    pub(super) fn address_into(
        &mut self,
        address: Address,
        base: u8,
        result: u8,
    ) -> Result<(), CompileError> {
        self.effective_address(address, base, false, result)
    }

    /// x16 = B + guest 有效地址：窗口加法并入最后一步，`[Xn]` 与 32 位截断各省一条。
    pub(super) fn host_address(&mut self, address: Address, base: u8) -> Result<(), CompileError> {
        self.effective_address(address, base, true, 16)
    }

    fn effective_address(
        &mut self,
        address: Address,
        base: u8,
        window: bool,
        result: u8,
    ) -> Result<(), CompileError> {
        if let Some((_, relative)) = address.constant()
            && !relative
        {
            self.rebase_safe = false;
        }
        // 各步骤写 x16；最后一步留在 last，结束时把 Rd 换成 result 再发射。其余直接
        // 发射的代码之前先送出 last，保持原顺序。
        let mut last: Option<u32> = None;
        let flush = |compiler: &mut Self, last: &mut Option<u32>| {
            if let Some(word) = last.take() {
                compiler.code.push_u32(word);
            }
        };
        // 第一条运算直接读基址寄存器，不先复制到 x16；寄存器 31 在这些编码里是 SP，
        // 不是基址的 XZR，因此仍先复制。
        let mut source = if base == 31 {
            dynasm!(self.code; .arch aarch64; mov x16, xzr);
            16
        } else {
            u32::from(base)
        };
        if let Some(index) = address.index {
            if index.shift > 4 {
                return Err(CompileError::Unsupported("address index shift"));
            }
            let register = self.read(Value::Register(index.register), 17)?;
            // ADD (extended register) 也覆盖 X64 的 LSL；不修改 NZCV。
            last = Some(
                0x8b20_0000
                    | (u32::from(register) << 16)
                    | (index.extend.encoding() << 13)
                    | (u32::from(index.shift) << 10)
                    | (source << 5)
                    | 16,
            );
            source = 16;
        }
        if address.displacement != 0 {
            let amount = address.displacement.unsigned_abs();
            // ADD/SUB (immediate)：12 位立即数，可左移 12 位；24 位以内至多两条。
            let opcode = if address.displacement < 0 {
                0xd100_0000
            } else {
                0x9100_0000
            };
            if amount < 1 << 24 {
                for (shift, part) in [(1, amount >> 12), (0, amount & 0xfff)] {
                    if part != 0 {
                        flush(self, &mut last);
                        last = Some(
                            opcode | (shift << 22) | ((part as u32) << 10) | (source << 5) | 16,
                        );
                        source = 16;
                    }
                }
            } else {
                flush(self, &mut last);
                self.constant(17, address.displacement as u64);
                last = Some(0x8b11_0000 | (source << 5) | 16); // ADD x16, Xsource, x17
                source = 16;
            }
        }
        // 剩余的截断、段基址与窗口加法：ADD 的扩展寄存器形式同时完成 32 位零扩展。
        if address.segment.is_some() {
            flush(self, &mut last);
        }
        let tls = address
            .segment
            .map(|slot| u32::from(self.read_tls(slot, 17)));
        let mut addends = tls.into_iter().chain(window.then_some(27));
        let result = u32::from(result);
        match addends.next() {
            None if address.address32 => {
                flush(self, &mut last);
                dynasm!(self.code; .arch aarch64; mov W(result as u8), W(source as u8))
            }
            None => match last.take() {
                Some(word) => self.code.push_u32(word & !31 | result),
                None if source != result => {
                    dynasm!(self.code; .arch aarch64; mov X(result as u8), X(source as u8))
                }
                None => {}
            },
            Some(first) => {
                flush(self, &mut last);
                // ADD Xd, Xn, Xm / ADD Xd, Xn, Wm, UXTW。
                let extend = if address.address32 {
                    0x8b20_4000
                } else {
                    0x8b00_0000
                };
                let mut word = extend | (source << 16) | (first << 5) | 16;
                for addend in addends {
                    self.code.push_u32(word);
                    word = 0x8b00_0000 | (addend << 16) | (16 << 5) | 16;
                }
                self.code.push_u32(word & !31 | result);
            }
        }
        Ok(())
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

    /// x64 内存源操作数：以最短的寻址形式把 width 字节零扩展读入 target（不是 guest
    /// 状态）。读取未成功时按原指令恢复，x19–x22 的延迟记录仍在寄存器中。
    pub(in crate::backend) fn x64_load_source(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        target: u8,
    ) -> Result<(), CompileError> {
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            width.bits() / 8,
            instruction,
            Access::Read,
            true,
        )?;
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code.push_u32(operand.encode(target, width, 1));
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        Ok(())
    }

    /// `register_form` 为假时（LDAR/STLR 只有 `[Xn]` 形式）不使用寄存器偏移编码。
    fn mapped_address(
        &mut self,
        address: MemoryAddress,
        bytes: u8,
        instruction: &Instruction,
        access: Access,
        register_form: bool,
    ) -> Result<MemoryOperand, CompileError> {
        let address = match address {
            MemoryAddress::Offset(address) => address,
            MemoryAddress::Indexed { base, offset, mode } => {
                if self.isa != crate::source::Isa::A64 || !(-256..=255).contains(&offset) {
                    return Err(CompileError::Unsupported("indexed memory address"));
                }
                let stored =
                    matches!(access, Access::Write(Value::Register(source)) if source == base);
                if let Some(operand) = register_form
                    .then(|| self.register_offset_index(instruction, base, offset, mode, stored))
                    .flatten()
                {
                    return Ok(operand);
                }
                let imm9 = (u32::from(offset as u16) & 511) << 12;
                let indexed = (if mode == IndexMode::Pre { 3 } else { 1 }) << 10;
                let rn = self.register_base(Value::Register(base), instruction, access)?;
                // SP: the native writeback is the commit. Reserved bases: native
                // writeback into x16, committed to the Frame afterwards.
                return Ok(MemoryOperand {
                    writeback: (rn == 16).then_some(base),
                    ..MemoryOperand::direct(0x3800_0000 | imm9 | indexed | (rn << 5))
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
            let fields = if register_form {
                0x3820_6800 | (16 << 16) | (27 << 5)
            } else {
                dynasm!(self.code; .arch aarch64; add x16, x27, x16);
                0x3900_0000 | (16 << 5)
            };
            return Ok(MemoryOperand {
                original_base: false,
                ..MemoryOperand::direct(fields)
            });
        }
        let plain = !address.address32 && address.segment.is_none();
        let scale = u32::from(bytes);
        let fields = if plain && address.index.is_none() {
            Self::displacement_fields(address.displacement, scale)
        } else {
            None
        };
        if let Some(fields) = fields {
            // [Xn] 用 [X27, Xhw] 一条指令访存；SP 与未驻留保留寄存器仍按基址映射。
            if register_form
                && address.displacement == 0
                && let Value::Register(base) = address.base
                && let Some(index) = self.hardware_register(base)
            {
                return Ok(MemoryOperand {
                    native_base: true,
                    cached_base: self.a64_reuse_base,
                    ..MemoryOperand::direct(0x3820_6800 | (u32::from(index) << 16) | (27 << 5))
                });
            }
            let (rn, cached_base) = match self.shadow_of(&address) {
                Some(shadow) => (u32::from(shadow), self.a64_reuse_base),
                None if register_form => {
                    self.register_base_reusing(address.base, instruction, access)?
                }
                None => (self.register_base(address.base, instruction, access)?, None),
            };
            return Ok(MemoryOperand {
                cached_base,
                ..MemoryOperand::direct(fields | (rn << 5))
            });
        }
        if plain
            && address.displacement == 0
            && let Some(index) = address.index
            && (index.shift == 0 || u32::from(index.shift) == scale.trailing_zeros())
            && (access.index_scratch()
                || matches!(index.register, Register::Zero)
                || self.hardware_register(index.register).is_some())
        {
            let (rn, cached_base) = match self.shadow_of(&address) {
                Some(shadow) => (u32::from(shadow), self.a64_reuse_base),
                None if register_form => {
                    self.register_base_reusing(address.base, instruction, access)?
                }
                None => (self.register_base(address.base, instruction, access)?, None),
            };
            let register = self.read(Value::Register(index.register), 17)?;
            return Ok(MemoryOperand {
                native_index: Some(index.register),
                cached_base,
                ..MemoryOperand::direct(
                    0x3820_0800
                        | (u32::from(register) << 16)
                        | (index.extend.encoding() << 13)
                        | (u32::from(index.shift != 0) << 12)
                        | (rn << 5),
                )
            });
        }
        if let Some(shadow) = self.shadow_of(&address) {
            // 基址加索引再带位移：索引并入影子，位移并入访存的立即数。
            if register_form
                && let Some(fields) = Self::displacement_fields(address.displacement, scale)
            {
                self.address(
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
            self.address(address, shadow)?;
        } else if register_form && plain {
            // x16 只合成 guest 有效地址，窗口基址由寄存器偏移 `[X27, X16]` 加上。
            let base = self.memory_base(address.base, instruction, access)?;
            self.address(address, base)?;
            return Ok(MemoryOperand {
                original_base: false,
                ..MemoryOperand::direct(0x3820_6800 | (16 << 16) | (27 << 5))
            });
        } else {
            let base = self.memory_base(address.base, instruction, access)?;
            self.host_address(address, base)?;
        }
        Ok(MemoryOperand {
            original_base: false,
            ..MemoryOperand::direct(0x3900_0000 | (16 << 5))
        })
    }

    /// 访问宽度上的位移编码：按宽度缩放的无符号立即数，或 9 位带符号立即数。
    fn displacement_fields(displacement: i64, scale: u32) -> Option<u32> {
        if let Ok(offset) = u32::try_from(displacement)
            && offset.is_multiple_of(scale)
            && offset / scale < 4096
        {
            return Some(0x3900_0000 | ((offset / scale) << 10));
        }
        (-256..=255)
            .contains(&displacement)
            .then_some(0x3800_0000 | (((displacement as u32) & 511) << 12))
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
        let fields = 0x3820_6800 | (u32::from(index) << 16) | (27 << 5);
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

    /// `ADD/SUB Xn, Xn, #|delta|`，|delta| < 4096。
    fn add_immediate(index: u8, delta: i16) -> u32 {
        let operation = if delta < 0 { 0xd100_0000 } else { 0x9100_0000 };
        operation
            | (u32::from(delta.unsigned_abs()) << 10)
            | (u32::from(index) << 5)
            | u32::from(index)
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
        let fields = |offset: i64, mode: u32, rn: u32| {
            0x2800_0000 | (mode << 23) | (((offset / scale) as u32 & 127) << 15) | (rn << 5)
        };
        let address = match address {
            MemoryAddress::Indexed { base, offset, mode } => {
                if self.isa != crate::source::Isa::A64
                    || i64::from(offset) % scale != 0
                    || !(-64..=63).contains(&(i64::from(offset) / scale))
                {
                    return Err(CompileError::Unsupported("indexed pair memory address"));
                }
                let indexed = if mode == IndexMode::Pre { 3 } else { 1 };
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
                        ..MemoryOperand::direct(fields(i64::from(offset), 2, 16))
                    });
                }
                return Ok(MemoryOperand {
                    writeback: Some(base),
                    ..MemoryOperand::direct(fields(i64::from(offset), indexed, 16))
                });
            }
            MemoryAddress::Offset(address) => address,
        };
        if !address.address32
            && address.segment.is_none()
            && address.index.is_none()
            && address.displacement % scale == 0
            && (-64..=63).contains(&(address.displacement / scale))
        {
            let (rn, cached_base) = match self.shadow_of(&address) {
                Some(shadow) => (u32::from(shadow), self.a64_reuse_base),
                None => self.register_base_reusing(address.base, instruction, Access::Read)?,
            };
            return Ok(MemoryOperand {
                cached_base,
                ..MemoryOperand::direct(fields(address.displacement, 2, rn))
            });
        }
        let base = self.memory_base(address.base, instruction, Access::Read)?;
        self.host_address(address, base)?;
        Ok(MemoryOperand {
            original_base: false,
            ..MemoryOperand::direct(fields(0, 2, 16))
        })
    }
}
