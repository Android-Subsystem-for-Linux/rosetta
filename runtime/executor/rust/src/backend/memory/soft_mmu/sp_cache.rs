//! A64 块级 `SP` 基址缓存规划、块首守卫发射与同块 `[sp, #off]` 批量去优化 PC 收集。

use super::super::address::{add_extended_reg, add_sub_imm};
use super::{CompileError, Compiler, SoftMmuFastPath};
use crate::{
    backend::{aliases::Aliases, control::range::ConditionalBranch},
    frontend::Block,
    ir::*,
    soft_mmu::{PTE_EFF_R_BIT, PTE_EFF_W_BIT},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};
use std::collections::BTreeSet;

/// 收集 A64 块内全部以 `SP` 为基址的访存指令 PC（按升序去重），供运行时同块批量去优化，
/// 防止栈密集函数逐条触发重编撑爆 L1 Arena。非 A64 块返回空表。
#[cfg_attr(
    all(
        not(test),
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        ))
    ),
    expect(dead_code, reason = "consumed by A64 hosted runtime batch SP deopt")
)]
pub(crate) fn collect_block_sp_access_pcs(block: &Block) -> Vec<u64> {
    if block.source().isa() != Isa::A64 {
        return Vec::new();
    }
    let mut pcs = Vec::new();
    for inst in block.instructions() {
        if is_a64_sp_memory_op(&inst.operation) && pcs.last() != Some(&inst.pc) {
            pcs.push(inst.pc);
        }
    }
    pcs
}

pub(super) fn is_a64_sp_memory_op(op: &Operation) -> bool {
    let mem_uses_sp = |addr: MemoryAddress| match addr {
        MemoryAddress::Offset(address) => {
            address.base == Value::Register(Register::Sp)
                && address.index.is_none()
                && address.segment.is_none()
        }
        MemoryAddress::Indexed { base, .. } => base == Register::Sp,
    };
    match *op {
        Operation::Load { address, .. }
        | Operation::Store { address, .. }
        | Operation::LoadPair { address, .. }
        | Operation::StorePair { address, .. }
        | Operation::SimdMemory { address, .. } => mem_uses_sp(address),
        Operation::SimdStructure { base, .. }
        | Operation::CompareSwap { base, .. }
        | Operation::AtomicRmw { base, .. }
        | Operation::ExclusiveLoad { base, .. }
        | Operation::ExclusiveLoadPair { base, .. }
        | Operation::ExclusiveStore { base, .. }
        | Operation::ExclusiveStorePair { base, .. } => base == Register::Sp,
        _ => false,
    }
}

impl Compiler {
    /// 规划 A64 块级 `SP` 基址缓存：支持整块 `SP` 不变、序言固定 `sub/add sp, sp, #imm` 与尾声 SP 恢复。
    pub(super) fn plan_a64_sp_cache(
        instructions: &[Instruction],
        entry_pc: u64,
        targets: &BTreeSet<u64>,
        deopt_pcs: &BTreeSet<u64>,
        has_loop: bool,
        aliases: &mut Aliases,
    ) -> Option<SoftMmuFastPath> {
        let &carrier = aliases.free_gprs().first()?;
        let entry_pos = instructions.iter().position(|inst| inst.pc == entry_pc)?;
        let mut sp_write_positions: Vec<usize> = Vec::new();
        for (pos, inst) in instructions.iter().enumerate() {
            if Self::op_may_write_sp(&inst.operation) {
                sp_write_positions.push(pos);
            }
        }
        // 循环体内部若改写 SP 则放弃块级缓存。
        for (pos, inst) in instructions.iter().enumerate() {
            if let Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(target),
                ..
            } = inst.operation
                && let Some(target_pos) = instructions.iter().position(|i| i.pc == target)
                && target_pos <= pos
                && sp_write_positions
                    .iter()
                    .any(|&w| w >= target_pos && w <= pos)
            {
                return None;
            }
        }

        // 识别入口处可选的单一常系数序言调整 `add/sub sp, sp, #imm`（不被任何内部边跳入）。
        let mut sp_delta: i32 = 0;
        let mut cache_start = 0usize;
        if entry_pos == 0
            && let Some(delta) = Self::const_sp_adjust(&instructions[0].operation)
            && !targets.contains(&instructions[0].pc)
            && (-4095..=4095).contains(&delta)
        {
            sp_delta = delta;
            cache_start = 1;
        }

        // 确定缓存区右边界：第一个位于 `cache_start..` 内的 SP 写指令之前（允许尾声恢复 SP）。
        let cache_end = sp_write_positions
            .iter()
            .copied()
            .find(|&w| w >= cache_start)
            .unwrap_or(instructions.len());
        for inst in &instructions[cache_end..] {
            if let Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(target),
                ..
            } = inst.operation
                && let Some(target_pos) = instructions.iter().position(|i| i.pc == target)
                && target_pos >= cache_start
                && target_pos < cache_end
            {
                return None;
            }
        }

        let mut cached_pcs = BTreeSet::new();
        let mut min_off = i32::MAX;
        let mut max_end = i32::MIN;
        let mut needs_read = false;
        let mut needs_write = false;
        for inst in &instructions[cache_start..cache_end] {
            if !deopt_pcs.contains(&inst.pc) {
                continue;
            }
            if let Some((off, bytes, is_read, is_write)) =
                Self::a64_sp_cacheable_access(&inst.operation)
            {
                cached_pcs.insert(inst.pc);
                min_off = min_off.min(off);
                max_end = max_end.max(off + bytes);
                needs_read |= is_read;
                needs_write |= is_write;
            }
        }
        if cached_pcs.is_empty() || (cached_pcs.len() < 2 && !has_loop) {
            return None;
        }
        let span = max_end.checked_sub(min_off)?;
        if span <= 0 || span > 4096 || !(-4095..=4095).contains(&min_off) {
            return None;
        }
        aliases.claim_saved_gprs([carrier]);
        Some(SoftMmuFastPath::A64SpCache {
            carrier,
            sp_delta,
            min_off,
            max_end,
            needs_read,
            needs_write,
            cached_pcs,
        })
    }

    fn const_sp_adjust(op: &Operation) -> Option<i32> {
        match *op {
            Operation::A64 {
                word,
                registers,
                writes,
                ..
            } if writes == 1
                && registers[0] == Some(Register::Sp)
                && registers[1] == Some(Register::Sp) =>
            {
                let imm12 = ((word >> 10) & 0xfff) as i32;
                let shift12 = (word & (1 << 22)) != 0;
                if shift12 {
                    return None;
                }
                match word & 0xffc0_03ff {
                    0x9100_03ff => Some(imm12),
                    0xd100_03ff => imm12.checked_neg(),
                    _ => None,
                }
            }
            Operation::Binary {
                kind,
                destination: Some(BinaryDestination::Register(Register::Sp)),
                left: Operand::Value(Value::Register(Register::Sp)),
                right: Operand::Value(Value::Immediate(imm)),
                width: Width::Double,
                flags: Flags::Preserve,
            } => {
                let imm = i32::try_from(imm).ok()?;
                match kind {
                    Binary::Add => Some(imm),
                    Binary::Sub => imm.checked_neg(),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn op_may_write_sp(op: &Operation) -> bool {
        match *op {
            Operation::Move { destination, .. }
            | Operation::Extend { destination, .. }
            | Operation::Address { destination, .. }
            | Operation::TlsRead { destination, .. } => destination == Register::Sp,
            Operation::Binary {
                destination: Some(BinaryDestination::Register(dst)),
                ..
            } => dst == Register::Sp,
            Operation::Binary {
                destination: None, ..
            }
            | Operation::ClearExclusive { .. }
            | Operation::Barrier { .. }
            | Operation::Pause
            | Operation::Nop
            | Operation::TlsWrite { .. }
            | Operation::Exit { .. }
            | Operation::Prefetch { .. }
            | Operation::Cache { .. } => false,
            Operation::Load {
                destination,
                address,
                ..
            } => {
                destination == Register::Sp
                    || matches!(
                        address,
                        MemoryAddress::Indexed {
                            base: Register::Sp,
                            ..
                        }
                    )
            }
            Operation::Store { address, .. }
            | Operation::StorePair { address, .. }
            | Operation::SimdMemory { address, .. } => {
                matches!(
                    address,
                    MemoryAddress::Indexed {
                        base: Register::Sp,
                        ..
                    }
                )
            }
            Operation::LoadPair {
                destinations,
                address,
                ..
            } => {
                destinations.contains(&Register::Sp)
                    || matches!(
                        address,
                        MemoryAddress::Indexed {
                            base: Register::Sp,
                            ..
                        }
                    )
            }
            Operation::SimdStructure { base, advance, .. } => {
                base == Register::Sp && advance.is_some()
            }
            Operation::A64 {
                registers, writes, ..
            } => registers
                .into_iter()
                .enumerate()
                .any(|(i, reg)| (writes & (1 << i)) != 0 && reg == Some(Register::Sp)),
            _ => true,
        }
    }

    /// 识别可用单条 `[X(carrier), #off]` 原生发射的 A64 `[sp, #off]` 访存。
    fn a64_sp_cacheable_access(op: &Operation) -> Option<(i32, i32, bool, bool)> {
        let plain_sp_offset = |addr: MemoryAddress| -> Option<i64> {
            let MemoryAddress::Offset(address) = addr else {
                return None;
            };
            if address.base == Value::Register(Register::Sp)
                && address.index.is_none()
                && address.segment.is_none()
                && address.address_width == AddressWidth::Bits64
            {
                Some(address.displacement)
            } else {
                None
            }
        };
        let fits_single = |disp: i64, scale: u32| -> bool {
            (u32::try_from(disp).is_ok_and(|o| o.is_multiple_of(scale) && o / scale < 4096))
                || (-256..=255).contains(&disp)
        };
        let fits_pair = |disp: i64, scale: i64| -> bool {
            disp % scale == 0 && (-64..=63).contains(&(disp / scale))
        };
        match *op {
            Operation::Load {
                address,
                width,
                ordering: Ordering::Plain,
                ..
            } => {
                let disp = plain_sp_offset(address)?;
                let bytes = i32::from(width.bits() / 8);
                fits_single(disp, bytes as u32).then_some((disp as i32, bytes, true, false))
            }
            Operation::Store {
                address,
                width,
                ordering: Ordering::Plain,
                ..
            } => {
                let disp = plain_sp_offset(address)?;
                let bytes = i32::from(width.bits() / 8);
                fits_single(disp, bytes as u32).then_some((disp as i32, bytes, false, true))
            }
            Operation::LoadPair { address, width, .. } => {
                let disp = plain_sp_offset(address)?;
                let elem = i32::from(width.bits() / 8);
                fits_pair(disp, i64::from(elem)).then_some((disp as i32, elem * 2, true, false))
            }
            Operation::StorePair { address, width, .. } => {
                let disp = plain_sp_offset(address)?;
                let elem = i32::from(width.bits() / 8);
                fits_pair(disp, i64::from(elem)).then_some((disp as i32, elem * 2, false, true))
            }
            Operation::SimdMemory {
                direction,
                registers,
                address,
                width,
                aligned: false,
            } => {
                let disp = plain_sp_offset(address)?;
                let elem = i32::from(width.bytes());
                let is_read = direction == MemoryDirection::Load;
                match registers {
                    SimdRegisters::Single(_) => fits_single(disp, elem as u32).then_some((
                        disp as i32,
                        elem,
                        is_read,
                        !is_read,
                    )),
                    SimdRegisters::Pair(_, _) => fits_pair(disp, i64::from(elem)).then_some((
                        disp as i32,
                        elem * 2,
                        is_read,
                        !is_read,
                    )),
                }
            }
            _ => None,
        }
    }

    /// 发射 A64 块级 `SP` 基址缓存守卫与一次翻译（零 NZCV 改写，支持 Uniform 与 M2 混合栈）。
    pub(super) fn emit_a64_sp_cache_guard(
        &mut self,
        carrier: u8,
        sp_delta: i32,
        min_off: i32,
        max_end: i32,
        needs_read: bool,
        needs_write: bool,
        slow_entry: DynamicLabel,
    ) -> Result<(), CompileError> {
        dynasm!(self.code; .arch aarch64; sub x16, sp, x27);
        if sp_delta != 0 {
            self.code.push_u32(add_sub_imm(
                sp_delta < 0,
                16,
                16,
                sp_delta.unsigned_abs(),
                false,
            ));
        }
        // 保持 SCTLR_EL1.SA0 16 字节 SP 对齐语义：非对齐 SP 转慢体触发精确 StackAlignment。
        dynasm!(self.code; .arch aarch64; and x17, x16, 15);
        self.conditional_branch(
            ConditionalBranch::Zero {
                register: 17,
                wide: true,
                nonzero: true,
            },
            slow_entry,
        );
        if min_off != 0 {
            self.code.push_u32(add_sub_imm(
                min_off < 0,
                16,
                16,
                min_off.unsigned_abs(),
                false,
            ));
        }
        let span = (max_end - min_off) as u32;
        if span > 1 {
            dynasm!(self.code; .arch aarch64;
                add x17, x16, span - 1;
                eor x17, x17, x16
            );
            self.conditional_branch(
                ConditionalBranch::Bit {
                    register: 17,
                    bit: 12,
                    nonzero: true,
                },
                slow_entry,
            );
        }
        self.load64(17, Frame::WINDOW_SIZE);
        dynasm!(self.code; .arch aarch64;
            sub x17, x16, x17;
            bic x17, x17, x16
        );
        self.conditional_branch(
            ConditionalBranch::Bit {
                register: 17,
                bit: 63,
                nonzero: false,
            },
            slow_entry,
        );
        self.load64(17, Frame::PAGE_TABLE);
        dynasm!(self.code; .arch aarch64;
            ror x16, x16, 12;
            ldr x17, [x17, w16, uxtw #3]
        );
        let uniform = self.code.new_dynamic_label();
        self.conditional_branch(
            ConditionalBranch::Zero {
                register: 17,
                wide: true,
                nonzero: false,
            },
            uniform,
        );
        if needs_read {
            self.conditional_branch(
                ConditionalBranch::Bit {
                    register: 17,
                    bit: PTE_EFF_R_BIT as u8,
                    nonzero: false,
                },
                slow_entry,
            );
        }
        if needs_write {
            self.conditional_branch(
                ConditionalBranch::Bit {
                    register: 17,
                    bit: PTE_EFF_W_BIT as u8,
                    nonzero: false,
                },
                slow_entry,
            );
        }
        dynasm!(self.code; .arch aarch64;
            and x17, x17, 0xffff_ffff_ffff_f000;
            =>uniform
        );
        if sp_delta == 0 {
            // `ADD X(carrier), SP, x17, UXTX #0`（硬件 SP = B + guest_sp）。
            self.code
                .push_u32(add_extended_reg(u32::from(carrier), 31, 17, Extend::Lsl, 0));
        } else {
            self.code.push_u32(add_sub_imm(
                sp_delta < 0,
                u32::from(carrier),
                31,
                sp_delta.unsigned_abs(),
                false,
            ));
            dynasm!(self.code; .arch aarch64; add X(carrier), X(carrier), x17);
        }
        Ok(())
    }
}
