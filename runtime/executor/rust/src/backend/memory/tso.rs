//! x64/x86 分级 TSO 强内存序发射（ARMv8.3+ LRCPC1/2/3 与 Half-Barrier 降级）。

use super::{Access, AddressMode, CompileError, Compiler, address::mem_uimm12_fields};
use crate::{backend::ActivePoint, ir::*, recovery::Pc};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

/// `DMB ISH`：全局内部可共享屏障，用于 Half-Barrier Store（同时保 Load->Store 与 Store->Store）。
pub(in crate::backend) const DMB_ISH: u32 = 0xd503_3bbf;
/// `DMB ISHLD`：读获取半屏障，用于 Half-Barrier Load（保 Load->Load 与 Load->Store）。
pub(in crate::backend) const DMB_ISHLD: u32 = 0xd503_39bf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) enum X64LoadOrder {
    Plain,
    Lrcpc2,
    Lrcpc1,
    HalfBarrier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) enum X64StoreOrder {
    Plain,
    Lrcpc2,
    Stlr,
    HalfBarrier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) enum X64SimdOrder {
    Plain,
    Lrcpc3,
    HalfBarrier,
}

/// `FEAT_LRCPC`：`LDAPRB`/`LDAPRH`/`LDAPR W`/`LDAPR X` (`[Xn|SP]`)。
pub(in crate::backend) fn encode_ldapr(width: Width, dst: u8, rn: u8) -> u32 {
    let size = width.bits().trailing_zeros() - 3;
    0x38bf_c000 | (size << 30) | (u32::from(rn) << 5) | u32::from(dst)
}

/// ARMv8.0：`STLRB`/`STLRH`/`STLR W`/`STLR X` (`[Xn|SP]`)。
pub(in crate::backend) fn encode_stlr(width: Width, src: u8, rn: u8) -> u32 {
    let size = width.bits().trailing_zeros() - 3;
    0x089f_fc00 | (size << 30) | (u32::from(rn) << 5) | u32::from(src)
}

/// `FEAT_LRCPC2`：标量 `LDAPUR*` (`[Xn|SP, #simm9]`)，`opc = 1` 零扩展、`2` 符扩 64、`3` 符扩 32。
pub(in crate::backend) fn encode_ldapur(
    width: Width,
    opc: u32,
    simm9: i32,
    dst: u8,
    rn: u8,
) -> u32 {
    debug_assert!((-256..=255).contains(&simm9));
    debug_assert!((1..=3).contains(&opc));
    let size = width.bits().trailing_zeros() - 3;
    0x1900_0000
        | (size << 30)
        | (opc << 22)
        | (((simm9 as u32) & 0x1ff) << 12)
        | (u32::from(rn) << 5)
        | u32::from(dst)
}

/// `FEAT_LRCPC2`：标量 `STLUR*` (`[Xn|SP, #simm9]`)。
pub(in crate::backend) fn encode_stlur(width: Width, simm9: i32, src: u8, rn: u8) -> u32 {
    debug_assert!((-256..=255).contains(&simm9));
    let size = width.bits().trailing_zeros() - 3;
    0x1900_0000
        | (size << 30)
        | (((simm9 as u32) & 0x1ff) << 12)
        | (u32::from(rn) << 5)
        | u32::from(src)
}

/// `FEAT_LRCPC3`：SIMD&FP `LDAPUR Bt/Ht/St/Dt/Qt, [Xn|SP, #simm9]`。
pub(in crate::backend) fn encode_simd_ldapur(
    width: SimdWidth,
    simm9: i32,
    dst_q: u8,
    rn: u8,
) -> u32 {
    debug_assert!((-256..=255).contains(&simm9));
    let (size, opc) = if width == SimdWidth::Quad {
        (0, 3)
    } else {
        (width.bytes().trailing_zeros(), 1)
    };
    0x1d00_0800
        | (size << 30)
        | (opc << 22)
        | (((simm9 as u32) & 0x1ff) << 12)
        | (u32::from(rn) << 5)
        | u32::from(dst_q)
}

/// `FEAT_LRCPC3`：SIMD&FP `STLUR Bt/Ht/St/Dt/Qt, [Xn|SP, #simm9]`。
pub(in crate::backend) fn encode_simd_stlur(
    width: SimdWidth,
    simm9: i32,
    src_q: u8,
    rn: u8,
) -> u32 {
    debug_assert!((-256..=255).contains(&simm9));
    let (size, opc) = if width == SimdWidth::Quad {
        (0, 2)
    } else {
        (width.bytes().trailing_zeros(), 0)
    };
    0x1d00_0800
        | (size << 30)
        | (opc << 22)
        | (((simm9 as u32) & 0x1ff) << 12)
        | (u32::from(rn) << 5)
        | u32::from(src_q)
}

impl Compiler {
    #[inline]
    pub(in crate::backend) fn is_tso_unaligned(&self, pc: u64) -> bool {
        self.tso_unaligned.contains(&pc)
    }

    #[inline]
    pub(in crate::backend) fn x64_load_order(&self, pc: u64) -> X64LoadOrder {
        if !self.isa.is_x86_family() || !self.x64_tso.orders_scalar_loads() {
            return X64LoadOrder::Plain;
        }
        if self.is_tso_unaligned(pc) {
            return X64LoadOrder::HalfBarrier;
        }
        if self.native_lrcpc2 {
            X64LoadOrder::Lrcpc2
        } else if self.native_lrcpc {
            X64LoadOrder::Lrcpc1
        } else {
            X64LoadOrder::HalfBarrier
        }
    }

    #[inline]
    pub(in crate::backend) fn x64_store_order(&self, pc: u64) -> X64StoreOrder {
        if !self.isa.is_x86_family() || !self.x64_tso.orders_scalar_stores() {
            return X64StoreOrder::Plain;
        }
        if self.is_tso_unaligned(pc) {
            return X64StoreOrder::HalfBarrier;
        }
        if self.native_lrcpc2 {
            X64StoreOrder::Lrcpc2
        } else {
            X64StoreOrder::Stlr
        }
    }

    #[inline]
    pub(in crate::backend) fn x64_simd_order(&self, pc: u64) -> X64SimdOrder {
        if !self.isa.is_x86_family() || !self.x64_tso.orders_simd() {
            return X64SimdOrder::Plain;
        }
        if self.is_tso_unaligned(pc) {
            return X64SimdOrder::HalfBarrier;
        }
        if self.native_lrcpc3 {
            X64SimdOrder::Lrcpc3
        } else {
            X64SimdOrder::HalfBarrier
        }
    }

    /// 在非 `memory=true` 恢复区间内发射非故障屏障/地址辅助指令，结束后还原原激活点。
    pub(in crate::backend) fn emit_non_memory_word(&mut self, word: u32) {
        let saved = self.active_point();
        if saved.memory {
            self.restore_point(ActivePoint {
                memory: false,
                ..saved
            });
        }
        self.code.push_u32(word);
        if saved.memory {
            self.restore_point(saved);
        }
    }

    /// 无 `LRCPC2` 时为 `LDAPR*` 补发标量符号扩展（目标恒为 scratch 寄存器）。
    pub(in crate::backend) fn emit_x64_sign_extend(&mut self, from: Width, to: Width, reg: u8) {
        match (from, to) {
            (Width::Byte, Width::Double) => dynasm!(self.code; .arch aarch64; sxtb X(reg), W(reg)),
            (Width::Half, Width::Double) => dynasm!(self.code; .arch aarch64; sxth X(reg), W(reg)),
            (Width::Word, Width::Double) => dynasm!(self.code; .arch aarch64; sxtw X(reg), W(reg)),
            (Width::Byte, Width::Word | Width::Half) => {
                dynasm!(self.code; .arch aarch64; sxtb W(reg), W(reg))
            }
            (Width::Half, Width::Word) => dynasm!(self.code; .arch aarch64; sxth W(reg), W(reg)),
            _ => unreachable!("validated signed load extension"),
        }
    }

    /// 供已带完整屏障或已知非对齐的原子回退路径直接发射普通标量 `LDR*`。
    pub(in crate::backend) fn emit_plain_load(&mut self, width: Width, dst: u8, base: u8) {
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            mem_uimm12_fields(0, u32::from(base)) | (size << 30) | (1 << 22) | u32::from(dst),
        );
    }

    /// 供已带完整屏障或已知非对齐的原子回退路径直接发射普通标量 `STR*`。
    pub(in crate::backend) fn emit_plain_store(&mut self, width: Width, src: u8, base: u8) {
        let size = width.bits().trailing_zeros() - 3;
        self.code
            .push_u32(mem_uimm12_fields(0, u32::from(base)) | (size << 30) | u32::from(src));
    }

    /// 统一 x64 标量零扩展加载（`[base]`）：按 `X64TsoMode` 与 `tso_unaligned` 自动选型。
    pub(in crate::backend) fn emit_x64_load(&mut self, pc: u64, width: Width, dst: u8, base: u8) {
        match self.x64_load_order(pc) {
            X64LoadOrder::Plain => self.emit_plain_load(width, dst, base),
            X64LoadOrder::Lrcpc2 => self.code.push_u32(encode_ldapur(width, 1, 0, dst, base)),
            X64LoadOrder::Lrcpc1 => self.code.push_u32(encode_ldapr(width, dst, base)),
            X64LoadOrder::HalfBarrier => {
                self.emit_plain_load(width, dst, base);
                self.emit_non_memory_word(DMB_ISHLD);
            }
        }
    }

    /// 统一 x64 标量存储（`[base]`）：按 `X64TsoMode` 与 `tso_unaligned` 自动选型。
    pub(in crate::backend) fn emit_x64_store(&mut self, pc: u64, width: Width, src: u8, base: u8) {
        match self.x64_store_order(pc) {
            X64StoreOrder::Plain => self.emit_plain_store(width, src, base),
            X64StoreOrder::Lrcpc2 => self.code.push_u32(encode_stlur(width, 0, src, base)),
            X64StoreOrder::Stlr => self.code.push_u32(encode_stlr(width, src, base)),
            X64StoreOrder::HalfBarrier => {
                self.emit_non_memory_word(DMB_ISH);
                self.emit_plain_store(width, src, base);
            }
        }
    }

    /// 带非负小偏移（`offset` 按宽度对齐且 `0 <= offset <= 255`）的统一标量加载；`LRCPC1` 使用 `scratch` 合成地址。
    pub(in crate::backend) fn emit_x64_load_offset(
        &mut self,
        pc: u64,
        width: Width,
        dst: u8,
        base: u8,
        offset: u32,
        scratch: u8,
    ) {
        debug_assert!(offset <= 255 && offset.is_multiple_of(u32::from(width.bits() / 8)));
        if offset == 0 {
            self.emit_x64_load(pc, width, dst, base);
            return;
        }
        let scale = u32::from(width.bits() / 8);
        let size = width.bits().trailing_zeros() - 3;
        let plain = mem_uimm12_fields(offset / scale, u32::from(base))
            | (size << 30)
            | (1 << 22)
            | u32::from(dst);
        match self.x64_load_order(pc) {
            X64LoadOrder::Plain => self.code.push_u32(plain),
            X64LoadOrder::Lrcpc2 => {
                self.code
                    .push_u32(encode_ldapur(width, 1, offset as i32, dst, base));
            }
            X64LoadOrder::Lrcpc1 => {
                let add = super::address::add_sub_imm(
                    false,
                    u32::from(scratch),
                    u32::from(base),
                    offset,
                    false,
                );
                self.emit_non_memory_word(add);
                self.code.push_u32(encode_ldapr(width, dst, scratch));
            }
            X64LoadOrder::HalfBarrier => {
                self.code.push_u32(plain);
                self.emit_non_memory_word(DMB_ISHLD);
            }
        }
    }

    /// 带非负小偏移（`offset` 按宽度对齐且 `0 <= offset <= 255`）的统一标量存储；`STLR` 使用 `scratch` 合成地址。
    pub(in crate::backend) fn emit_x64_store_offset(
        &mut self,
        pc: u64,
        width: Width,
        src: u8,
        base: u8,
        offset: u32,
        scratch: u8,
    ) {
        debug_assert!(offset <= 255 && offset.is_multiple_of(u32::from(width.bits() / 8)));
        if offset == 0 {
            self.emit_x64_store(pc, width, src, base);
            return;
        }
        let scale = u32::from(width.bits() / 8);
        let size = width.bits().trailing_zeros() - 3;
        let plain =
            mem_uimm12_fields(offset / scale, u32::from(base)) | (size << 30) | u32::from(src);
        match self.x64_store_order(pc) {
            X64StoreOrder::Plain => self.code.push_u32(plain),
            X64StoreOrder::Lrcpc2 => {
                self.code
                    .push_u32(encode_stlur(width, offset as i32, src, base));
            }
            X64StoreOrder::Stlr => {
                let add = super::address::add_sub_imm(
                    false,
                    u32::from(scratch),
                    u32::from(base),
                    offset,
                    false,
                );
                self.emit_non_memory_word(add);
                self.code.push_u32(encode_stlr(width, src, scratch));
            }
            X64StoreOrder::HalfBarrier => {
                self.emit_non_memory_word(DMB_ISH);
                self.code.push_u32(plain);
            }
        }
    }

    /// 统一 x64 SIMD 加载（`[base]`）：档位 `Full` 用 LRCPC3 `LDAPUR` 或 Half-Barrier。
    pub(in crate::backend) fn emit_x64_simd_load(
        &mut self,
        pc: u64,
        width: SimdWidth,
        dst_q: u8,
        base: u8,
    ) {
        let plain = Self::simd_transfer(mem_uimm12_fields(0, u32::from(base)), width, true, dst_q);
        match self.x64_simd_order(pc) {
            X64SimdOrder::Plain => self.code.push_u32(plain),
            X64SimdOrder::Lrcpc3 => {
                self.code
                    .push_u32(encode_simd_ldapur(width, 0, dst_q, base));
            }
            X64SimdOrder::HalfBarrier => {
                self.code.push_u32(plain);
                self.emit_non_memory_word(DMB_ISHLD);
            }
        }
    }

    /// x64 内存源操作数：按当前 TSO 档位以最短寻址形式把 `width` 字节零扩展读入 `target`
    /// （不是 guest 状态）。读取未成功时按原指令恢复，x19–x22 的延迟记录仍在寄存器中。
    pub(in crate::backend) fn x64_load_source(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        target: u8,
    ) -> Result<(), CompileError> {
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(());
            }
            self.x64_soft_mmu_load_ea(instruction, width, target, 0, Pc::Guest(instruction.pc), 0);
            return Ok(());
        }
        let order = self.x64_load_order(instruction.pc);
        let mode = match order {
            X64LoadOrder::Plain | X64LoadOrder::HalfBarrier => AddressMode::General,
            X64LoadOrder::Lrcpc2 => AddressMode::UnscaledImm9,
            X64LoadOrder::Lrcpc1 => AddressMode::BaseOnly,
        };
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            width.bits() / 8,
            instruction,
            Access::Read,
            mode,
        )?;
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        let word = match order {
            X64LoadOrder::Plain | X64LoadOrder::HalfBarrier => operand.encode(target, width, 1),
            X64LoadOrder::Lrcpc2 => encode_ldapur(width, 1, operand.simm9, target, operand.rn()),
            X64LoadOrder::Lrcpc1 => encode_ldapr(width, target, operand.rn()),
        };
        self.code.push_u32(word);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if order == X64LoadOrder::HalfBarrier {
            self.code.push_u32(DMB_ISHLD);
        }
        Ok(())
    }

    /// x64 内存目的存储：按当前 TSO 档位以最短寻址形式把暂存寄存器 `source`（非 x16/x17）
    /// 写入 `address`，供 x87 缓存段 `FST`/`FSTP` 复用 `LDAPUR`/`STLUR [Xshadow, #simm9]`。
    pub(in crate::backend) fn x64_store_scratch(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        source: u8,
    ) -> Result<(), CompileError> {
        debug_assert!(!matches!(source, 16 | 17));
        let order = self.x64_store_order(instruction.pc);
        let mode = match order {
            X64StoreOrder::Plain | X64StoreOrder::HalfBarrier => AddressMode::General,
            X64StoreOrder::Lrcpc2 => AddressMode::UnscaledImm9,
            X64StoreOrder::Stlr => AddressMode::BaseOnly,
        };
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            width.bits() / 8,
            instruction,
            Access::Read,
            mode,
        )?;
        if order == X64StoreOrder::HalfBarrier {
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            self.code.push_u32(DMB_ISH);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        let word = match order {
            X64StoreOrder::Plain | X64StoreOrder::HalfBarrier => operand.encode(source, width, 0),
            X64StoreOrder::Lrcpc2 => encode_stlur(width, operand.simm9, source, operand.rn()),
            X64StoreOrder::Stlr => encode_stlr(width, source, operand.rn()),
        };
        self.code.push_u32(word);
        Ok(())
    }

    /// 统一 x64 SIMD 存储（`[base]`）：档位 `Full` 用 LRCPC3 `STLUR` 或 Half-Barrier。
    pub(in crate::backend) fn emit_x64_simd_store(
        &mut self,
        pc: u64,
        width: SimdWidth,
        src_q: u8,
        base: u8,
    ) {
        let plain = Self::simd_transfer(mem_uimm12_fields(0, u32::from(base)), width, false, src_q);
        match self.x64_simd_order(pc) {
            X64SimdOrder::Plain => self.code.push_u32(plain),
            X64SimdOrder::Lrcpc3 => {
                self.code.push_u32(encode_simd_stlur(width, 0, src_q, base));
            }
            X64SimdOrder::HalfBarrier => {
                self.emit_non_memory_word(DMB_ISH);
                self.code.push_u32(plain);
            }
        }
    }
}
