//! A64 独占区整区 Soft-MMU 策略规划与跨 4 KiB 原子操作 `AtomicSync` 排他入口。

use super::{A64ExclusiveSoftMmu, CompileError, Compiler};
use crate::{
    backend::aliases::Aliases,
    ir::*,
    recovery::Pc,
    soft_mmu::SoftMmuMode,
    state::{Frame, NativeControl},
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};
use std::collections::BTreeSet;

impl Compiler {
    /// A64 块入口发射 `AtomicSync` 排他进入检查（用于 `A64ExclusiveSoftMmu::AtomicSync`）。
    pub(in crate::backend) fn emit_a64_atomic_sync_entry(
        &mut self,
        entry_pc: u64,
    ) -> Result<(), CompileError> {
        let in_atomic = self.code.new_dynamic_label();
        self.load64(16, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr x16, [x16, NativeControl::ATOMIC_EXCLUSIVE];
            cbnz x16, =>in_atomic
        );
        self.exit(ExitKind::AtomicBegin, Value::Immediate(entry_pc), 0)?;
        self.code.dynamic_label(in_atomic);
        self.checkpoint(Pc::Guest(entry_pc), 0, false);
        // 清零局部独占活跃标志（`Frame::SOFT_MMU_VAL[1]`）；`LDXR`/`LDXP` 置 1，`CLREX`/`STXR` 清 0。
        self.store64(31, Frame::SOFT_MMU_VAL + 8);
        Ok(())
    }

    /// 规划 A64 独占区的整区 Soft-MMU 策略：`PreResolved`（零额外访存）或 `AtomicSync` 回退。
    pub(in crate::backend) fn plan_a64_exclusive_soft_mmu(
        instructions: &[Instruction],
        entry_pc: u64,
        targets: &BTreeSet<u64>,
        mode: SoftMmuMode<'_>,
        aliases: &mut Aliases,
    ) -> A64ExclusiveSoftMmu {
        if !aliases.is_exclusive() || !instructions.iter().any(|inst| mode.deopts_pc(inst.pc)) {
            return A64ExclusiveSoftMmu::None;
        }
        let mut common_base: Option<Register> = None;
        let mut first_load: Option<usize> = None;
        let mut last_store: Option<usize> = None;
        for (pos, inst) in instructions.iter().enumerate() {
            let (base, is_load) = match inst.operation {
                Operation::ExclusiveLoad { base, .. }
                | Operation::ExclusiveLoadPair { base, .. } => (base, true),
                Operation::ExclusiveStore { base, .. }
                | Operation::ExclusiveStorePair { base, .. } => (base, false),
                _ => continue,
            };
            if !matches!(base, Register::Gpr(_) | Register::Sp) {
                return A64ExclusiveSoftMmu::AtomicSync;
            }
            match common_base {
                None => common_base = Some(base),
                Some(prev) if prev != base => return A64ExclusiveSoftMmu::AtomicSync,
                Some(_) => {}
            }
            if is_load {
                if first_load.is_none() {
                    first_load = Some(pos);
                }
            } else {
                if first_load.is_none() {
                    return A64ExclusiveSoftMmu::AtomicSync;
                }
                last_store = Some(pos);
            }
        }
        let Some(base) = common_base else {
            return A64ExclusiveSoftMmu::AtomicSync;
        };
        let Some(first_load) = first_load else {
            return A64ExclusiveSoftMmu::AtomicSync;
        };
        let window_end = last_store.unwrap_or(first_load);
        // 检查进入点或外部跳转不会绕过首个 LDXR 直接落入 LDXR..STXR 之间。
        for inst in &instructions[first_load + 1..=window_end] {
            if inst.pc == entry_pc || targets.contains(&inst.pc) {
                return A64ExclusiveSoftMmu::AtomicSync;
            }
        }
        // LDXR..STXR 窗口内不允许夹杂其他访存，也不允许改写 `base`。
        for inst in &instructions[first_load..=window_end] {
            if Self::op_touches_other_memory(&inst.operation)
                || Self::op_may_write_register(&inst.operation, base)
            {
                return A64ExclusiveSoftMmu::AtomicSync;
            }
        }
        match aliases.allocate_exclusive_carrier(instructions) {
            Some(carrier) => A64ExclusiveSoftMmu::PreResolved { base, carrier },
            None => A64ExclusiveSoftMmu::AtomicSync,
        }
    }

    fn op_touches_other_memory(op: &Operation) -> bool {
        matches!(
            op,
            Operation::Load { .. }
                | Operation::Store { .. }
                | Operation::LoadPair { .. }
                | Operation::StorePair { .. }
                | Operation::SimdMemory { .. }
                | Operation::SimdStructure { .. }
                | Operation::AtomicRmw { .. }
                | Operation::CompareSwap { .. }
                | Operation::Cache { .. }
                | Operation::Prefetch { .. }
        )
    }

    fn op_may_write_register(op: &Operation, target: Register) -> bool {
        match *op {
            Operation::Move { destination, .. }
            | Operation::Extend { destination, .. }
            | Operation::Address { destination, .. }
            | Operation::TlsRead { destination, .. }
            | Operation::ExclusiveLoad { destination, .. }
            | Operation::ExclusiveStore {
                status: destination,
                ..
            }
            | Operation::ExclusiveStorePair {
                status: destination,
                ..
            } => destination == target,
            Operation::ExclusiveLoadPair { destinations, .. } => {
                destinations[0] == target || destinations[1] == target
            }
            Operation::Binary {
                destination: Some(BinaryDestination::Register(destination)),
                ..
            } => destination == target,
            Operation::A64 {
                registers, writes, ..
            } => registers
                .into_iter()
                .enumerate()
                .any(|(i, reg)| (writes & (1 << i)) != 0 && reg == Some(target)),
            Operation::Exit {
                kind: ExitKind::Call,
                ..
            } => target == Register::Gpr(30),
            Operation::ClearExclusive { .. }
            | Operation::Barrier { .. }
            | Operation::Pause
            | Operation::Nop
            | Operation::TlsWrite { .. }
            | Operation::Binary {
                destination: None, ..
            }
            | Operation::Exit { .. } => false,
            _ => true,
        }
    }

    /// 非独占 A64 块内，当去优化的 `CompareSwap`/`AtomicRmw`（`width > Byte`）需要跨 4 KiB
    /// `AtomicBegin`/`AtomicComplete` 串行化时，向 `entries` 登记重入续点。
    pub(in crate::backend) fn a64_needs_atomic_exclusion(
        operation: &Operation,
        pc: u64,
        mode: SoftMmuMode<'_>,
    ) -> bool {
        mode.deopts_pc(pc)
            && matches!(
                operation,
                Operation::CompareSwap { width, .. } | Operation::AtomicRmw { width, .. }
                    if *width != Width::Byte
            )
    }

    /// A64 跨 4 KiB `CAS`/`LDOP` 独占串行化入口（不触碰 x64 `x19..x22` 延迟记录）。
    pub(in crate::backend) fn a64_atomic_begin_exclusive(
        &mut self,
        instruction: &Instruction,
        layout: u32,
    ) -> Result<(), CompileError> {
        let serial = self.code.new_dynamic_label();
        self.load64(16, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr x16, [x16, NativeControl::ATOMIC_EXCLUSIVE];
            cbnz x16, =>serial
        );
        self.exit(
            ExitKind::AtomicBegin,
            Value::Immediate(instruction.pc),
            instruction.length,
        )?;
        self.code.dynamic_label(serial);
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        Ok(())
    }

    /// 排他原子操作后的释放（与 `x64_atomic_complete` 共用 `ExitKind::AtomicComplete`）。
    pub(in crate::backend) fn a64_atomic_complete(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        let parallel = self.code.new_dynamic_label();
        self.load64(16, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr x16, [x16, NativeControl::ATOMIC_EXCLUSIVE];
            cbz x16, =>parallel
        );
        self.exit(
            ExitKind::AtomicComplete,
            Value::Immediate(instruction.next_pc()),
            0,
        )?;
        self.code.dynamic_label(parallel);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
