//! AArch64 访存与地址计算的指令字编码辅助及有效地址发射。

use super::{CompileError, Compiler};
use crate::ir::*;
use dynasm::dynasm;
use dynasmrt::DynasmApi;

const ADD_IMM32: u32 = 0x1100_0000;
const SUB_IMM32: u32 = 0x5100_0000;
const ADD_SHIFTED_REG32: u32 = 0x0b00_0000;
const ADD_IMM64: u32 = 0x9100_0000;
const SUB_IMM64: u32 = 0xd100_0000;
const ADD_SHIFTED_REG64: u32 = 0x8b00_0000;
const ADD_EXTENDED_REG64: u32 = 0x8b20_0000;
const MEM_IMM9_BASE: u32 = 0x3800_0000;
const MEM_UIMM12_BASE: u32 = 0x3900_0000;
const MEM_REG_OFFSET_BASE: u32 = 0x3820_0800;
const PAIR_BASE: u32 = 0x2800_0000;

pub(super) const MEM_UNSCALED: u32 = 0;
pub(super) const MEM_POST_INDEX: u32 = 1;
pub(super) const MEM_PRE_INDEX: u32 = 3;

pub(super) const PAIR_POST_INDEX: u32 = 1;
pub(super) const PAIR_SIGNED_OFFSET: u32 = 2;
pub(super) const PAIR_PRE_INDEX: u32 = 3;

const fn extend_encoding(extend: Extend) -> u32 {
    match extend {
        Extend::Uxtw => 2,
        Extend::Lsl => 3,
        Extend::Sxtw => 6,
        Extend::Sxtx => 7,
    }
}

/// `ADD/SUB Xd/Wd, Xn/Wn, #imm12{, LSL #12}`。
pub(super) const fn add_sub_imm(
    subtract: bool,
    rd: u32,
    rn: u32,
    imm12: u32,
    shift12: bool,
) -> u32 {
    let opcode = if subtract { SUB_IMM64 } else { ADD_IMM64 };
    let shift = if shift12 { 1 << 22 } else { 0 };
    opcode | shift | (imm12 << 10) | (rn << 5) | rd
}

const fn add_sub_imm32(subtract: bool, rd: u32, rn: u32, imm12: u32, shift12: bool) -> u32 {
    let opcode = if subtract { SUB_IMM32 } else { ADD_IMM32 };
    let shift = if shift12 { 1 << 22 } else { 0 };
    opcode | shift | (imm12 << 10) | (rn << 5) | rd
}

/// `ADD Xd, Xn, Xm`（无移位）。
pub(super) const fn add_reg(rd: u32, rn: u32, rm: u32) -> u32 {
    ADD_SHIFTED_REG64 | (rm << 16) | (rn << 5) | rd
}

const fn add_shifted_reg32(rd: u32, rn: u32, rm: u32, shift: u32) -> u32 {
    ADD_SHIFTED_REG32 | (rm << 16) | (shift << 10) | (rn << 5) | rd
}

/// `ADD Xd, Xn, Wm/Xm, <extend> {#shift}`。
pub(super) const fn add_extended_reg(rd: u32, rn: u32, rm: u32, extend: Extend, shift: u32) -> u32 {
    ADD_EXTENDED_REG64
        | (rm << 16)
        | (extend_encoding(extend) << 13)
        | (shift << 10)
        | (rn << 5)
        | rd
}

/// 替换指令字中的目的寄存器字段 `Rd`（bits 0..5）。
pub(super) const fn with_rd(word: u32, rd: u32) -> u32 {
    (word & !31) | rd
}

/// 单寄存器访存 9 位有符号位移（未缩放 / 前索引 / 后索引）寻址字段。
pub(super) const fn mem_imm9_fields(offset: i32, mode: u32, rn: u32) -> u32 {
    MEM_IMM9_BASE | (((offset as u32) & 511) << 12) | (mode << 10) | (rn << 5)
}

/// 单寄存器访存 12 位按宽度缩放无符号位移寻址字段。
pub(super) const fn mem_uimm12_fields(scaled_offset: u32, rn: u32) -> u32 {
    MEM_UIMM12_BASE | (scaled_offset << 10) | (rn << 5)
}

/// 单寄存器访存寄存器偏移 `[Xn, Wm/Xm, <extend> {#scale}]` 寻址字段。
pub(super) const fn mem_reg_fields(rn: u32, rm: u32, extend: Extend, scaled: bool) -> u32 {
    let s = if scaled { 1 << 12 } else { 0 };
    MEM_REG_OFFSET_BASE | (rm << 16) | (extend_encoding(extend) << 13) | s | (rn << 5)
}

/// 成对访存 `LDP/STP` 7 位按宽度缩放有符号位移寻址字段。
pub(super) const fn pair_fields(scaled_offset: i64, mode: u32, rn: u32) -> u32 {
    PAIR_BASE | (mode << 23) | (((scaled_offset as u32) & 127) << 15) | (rn << 5)
}

/// 访问宽度上的位移编码：按宽度缩放的无符号立即数，或 9 位带符号立即数。
pub(super) fn displacement_fields(displacement: i64, scale: u32) -> Option<u32> {
    if let Ok(offset) = u32::try_from(displacement)
        && offset.is_multiple_of(scale)
        && offset / scale < 4096
    {
        return Some(mem_uimm12_fields(offset / scale, 0));
    }
    (-256..=255)
        .contains(&displacement)
        .then_some(mem_imm9_fields(displacement as i32, MEM_UNSCALED, 0))
}

impl Compiler {
    /// `ADD/SUB Xn, Xn, #|delta|`，|delta| < 4096。
    pub(super) fn add_immediate(index: u8, delta: i16) -> u32 {
        add_sub_imm(
            delta < 0,
            u32::from(index),
            u32::from(index),
            u32::from(delta.unsigned_abs()),
            false,
        )
    }

    /// x16 = guest 有效地址。
    pub(in crate::backend) fn address(
        &mut self,
        address: Address,
        base: u8,
    ) -> Result<(), CompileError> {
        self.effective_address(address, base, false, 16)
    }

    /// X{result} = guest 有效地址（LEA）：只有最后一条写 result，之前的步骤在 x16。
    /// result 不被打断成只写一半的值。
    pub(in crate::backend) fn address_into(
        &mut self,
        address: Address,
        base: u8,
        result: u8,
    ) -> Result<(), CompileError> {
        self.effective_address(address, base, false, result)
    }

    /// x16 = shadow + guest 位移（及可选 64 位索引）：`shadow` 已含 64 位窗口基址，按 64 位
    /// 累加避免对 `Isa::X86` 截断高 32 位。
    pub(in crate::backend) fn shadow_address(
        &mut self,
        address: Address,
        shadow: u8,
    ) -> Result<(), CompileError> {
        self.effective_address(
            Address {
                address_width: AddressWidth::Bits64,
                ..address
            },
            shadow,
            false,
            16,
        )
    }

    /// x16 = B + guest 有效地址：窗口加法并入最后一步，`[Xn]` 与 32 位截断各省一条。
    pub(in crate::backend) fn host_address(
        &mut self,
        address: Address,
        base: u8,
    ) -> Result<(), CompileError> {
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
        // 无段覆盖、不叠加窗口基址的 32 位地址直接用 32 位 ADD/SUB 写回 result，
        // 硬件自动按 2^32 回绕并清零高 32 位，省掉尾部的 `mov W(result), w16`。
        let direct32 = address.address_width == AddressWidth::Bits32
            && !window
            && address.segment.is_none()
            && address.index.is_none_or(|idx| idx.extend == Extend::Lsl);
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
            last = Some(if direct32 {
                add_shifted_reg32(16, source, u32::from(register), u32::from(index.shift))
            } else {
                add_extended_reg(
                    16,
                    source,
                    u32::from(register),
                    index.extend,
                    u32::from(index.shift),
                )
            });
            source = 16;
        }
        if address.displacement != 0 {
            let amount = address.displacement.unsigned_abs();
            // ADD/SUB (immediate)：12 位立即数，可左移 12 位；24 位以内至多两条。
            let subtract = address.displacement < 0;
            if amount < 1 << 24 {
                for (shift12, part) in [(true, amount >> 12), (false, amount & 0xfff)] {
                    if part != 0 {
                        flush(self, &mut last);
                        last = Some(if direct32 {
                            add_sub_imm32(subtract, 16, source, part as u32, shift12)
                        } else {
                            add_sub_imm(subtract, 16, source, part as u32, shift12)
                        });
                        source = 16;
                    }
                }
            } else {
                flush(self, &mut last);
                self.constant(17, address.displacement as u64);
                last = Some(if direct32 {
                    add_shifted_reg32(16, source, 17, 0)
                } else {
                    add_reg(16, source, 17)
                });
                source = 16;
            }
        }
        if direct32 {
            let result = u32::from(result);
            if let Some(word) = last.take() {
                self.code.push_u32(with_rd(word, result));
            } else {
                dynasm!(self.code; .arch aarch64; mov W(result as u8), W(source as u8));
            }
            return Ok(());
        }
        // 剩余的截断、段基址与窗口加法。
        // Isa::X86 保护模式 32 位线性地址必须先对 `(seg_base + ea) mod 2^32` 回绕再加窗口基址 X27。
        if address.segment.is_some() || address.address_width == AddressWidth::Bits16 {
            flush(self, &mut last);
        }
        if address.address_width == AddressWidth::Bits16 {
            dynasm!(self.code; .arch aarch64; and w16, W(source as u8), 0xffff);
            source = 16;
        }
        let tls = address
            .segment
            .map(|slot| u32::from(self.read_tls(slot, 17)));
        let result = u32::from(result);
        if self.isa == crate::source::Isa::X86 {
            if let Some(tls) = tls {
                dynasm!(self.code; .arch aarch64; add w16, W(tls as u8), W(source as u8));
                if window {
                    self.code.push_u32(with_rd(add_reg(16, 27, 16), result));
                } else if result != 16 {
                    dynasm!(self.code; .arch aarch64; mov X(result as u8), x16);
                }
            } else if window {
                flush(self, &mut last);
                let word = if address.address_width == AddressWidth::Bits32 {
                    add_extended_reg(16, 27, source, Extend::Uxtw, 0)
                } else {
                    add_reg(16, 27, source)
                };
                self.code.push_u32(with_rd(word, result));
            } else if address.address_width == AddressWidth::Bits32 {
                flush(self, &mut last);
                dynasm!(self.code; .arch aarch64; mov W(result as u8), W(source as u8));
            } else if let Some(word) = last.take() {
                self.code.push_u32(with_rd(word, result));
            } else if source != result {
                dynasm!(self.code; .arch aarch64; mov X(result as u8), X(source as u8));
            }
            return Ok(());
        }
        let mut addends = tls.into_iter().chain(window.then_some(27));
        let narrow32 = address.address_width == AddressWidth::Bits32;
        match addends.next() {
            None if narrow32 => {
                flush(self, &mut last);
                dynasm!(self.code; .arch aarch64; mov W(result as u8), W(source as u8))
            }
            None => match last.take() {
                Some(word) => self.code.push_u32(with_rd(word, result)),
                None if source != result => {
                    dynasm!(self.code; .arch aarch64; mov X(result as u8), X(source as u8))
                }
                None => {}
            },
            Some(first) => {
                flush(self, &mut last);
                // ADD Xd, Xn, Xm / ADD Xd, Xn, Wm, UXTW。
                let mut word = if narrow32 {
                    add_extended_reg(16, first, source, Extend::Uxtw, 0)
                } else {
                    add_reg(16, first, source)
                };
                for addend in addends {
                    self.code.push_u32(word);
                    word = add_reg(16, 16, addend);
                }
                self.code.push_u32(with_rd(word, result));
            }
        }
        Ok(())
    }
}
