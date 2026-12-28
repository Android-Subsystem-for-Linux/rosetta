//! 同步故障与控制中断的普通栈冷恢复及线程内小容量解码 LRU。
use super::*;
use crate::{
    backend::RecoveryTable,
    runtime::context::SignalContext,
    soft_mmu::{
        SOFT_MMU_BRK_CACHE_READ, SOFT_MMU_BRK_CACHE_WRITE, SOFT_MMU_BRK_OOB_READ,
        SOFT_MMU_BRK_OOB_WRITE, SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE,
    },
};

fn decode_soft_mmu_brk(pc: u64) -> Option<SoftMmuTrapKind> {
    if !pc.is_multiple_of(4) || pc == 0 {
        return None;
    }
    // SAFETY: `pc` 位于本次执行许可或线程私有单步暂存页的活代码段内，4 字节对齐可读。
    let word = unsafe { (pc as *const u32).read() };
    if (word & 0xffe0_001f) != 0xd420_0000 {
        return None;
    }
    match ((word >> 5) & 0xffff) as u16 {
        SOFT_MMU_BRK_SLOW_READ => Some(SoftMmuTrapKind::SlowRead),
        SOFT_MMU_BRK_SLOW_WRITE => Some(SoftMmuTrapKind::SlowWrite),
        SOFT_MMU_BRK_OOB_READ => Some(SoftMmuTrapKind::OobRead),
        SOFT_MMU_BRK_OOB_WRITE => Some(SoftMmuTrapKind::OobWrite),
        SOFT_MMU_BRK_CACHE_READ => Some(SoftMmuTrapKind::CacheRead),
        SOFT_MMU_BRK_CACHE_WRITE => Some(SoftMmuTrapKind::CacheWrite),
        _ => None,
    }
}

/// 线程内已解码恢复表的 LRU 缓存：热循环遇到频繁 Go 抢占或写故障时避免重复解码。
#[derive(Default)]
pub(super) struct RecoveryCache {
    entries: Vec<(u64, RecoveryTable)>,
}

impl RecoveryCache {
    const CAPACITY: usize = 64;

    fn get_or_decode(
        &mut self,
        executable: &Executable,
    ) -> Result<&RecoveryTable, crate::recovery::RecoveryError> {
        let id = executable.id();
        if let Some(index) = self.entries.iter().position(|(cached, _)| *cached == id) {
            if index != 0 {
                let entry = self.entries.remove(index);
                self.entries.insert(0, entry);
            }
            return Ok(&self.entries[0].1);
        }
        let decoded = executable.decode_recovery()?;
        if self.entries.len() == Self::CAPACITY {
            self.entries.pop();
        }
        self.entries.insert(0, (id, decoded));
        Ok(&self.entries[0].1)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }
}

impl Active {
    pub(super) unsafe fn redirect(&self, context: &mut SignalContext<'_>, interrupted: bool) {
        context.redirect(asm::fault_return_address(self.dit), self.frame as u64);
        if interrupted {
            context.set_return(asm::INTERRUPTED);
        }
    }

    /// PC 所在的产物与偏移；不在本次代码区或单步暂存页的已发布产物内时为 None。
    ///
    /// # Safety
    /// 当前线程正处于本次原生调用中，代码区或暂存页内正在执行的产物仍被持有。
    pub(super) unsafe fn owner(&self, pc: u64) -> Option<(PendingExecutable, u32)> {
        match self.owner {
            ActiveOwner::Arena(mapping) => {
                // SAFETY: 沿用 `owner` 前提，当前线程持有执行许可，mapping 存活。
                unsafe { (*mapping).owner(pc) }
                    .map(|(exec, offset)| (PendingExecutable::Arena(exec), offset))
            }
            ActiveOwner::Single(scratch) => {
                // SAFETY: 沿用 `owner` 前提，当前调用栈持有单步暂存产物。
                unsafe { (*scratch).owner_offset(pc) }
                    .map(|offset| (PendingExecutable::Single(scratch), offset))
            }
        }
    }
}

impl Registration {
    /// 在普通 Rust 栈上完成信号处理器捕获的故障或中断恢复。
    ///
    /// # Safety
    /// `pending.executable` 指向本次调用期间仍由 `Code` 或单步暂存页持有的不可变产物。
    pub(super) unsafe fn finish_recovery(
        &mut self,
        pending: &PendingRecovery,
        saved: &mut Frame,
        alias_pool: Option<&Range<u64>>,
    ) -> Result<Option<NativeOutcome>, SignalFailure> {
        let soft_mmu_brk = match pending.kind {
            RecoveryKind::Fault {
                signal: libc::SIGTRAP,
                ..
            } => decode_soft_mmu_brk(pending.native.pc),
            _ => None,
        };
        let is_hw_memory_fault = matches!(
            pending.kind,
            RecoveryKind::Fault {
                signal: libc::SIGSEGV | libc::SIGBUS,
                ..
            }
        );
        let recover_memory = is_hw_memory_fault || soft_mmu_brk.is_some();
        let (recovered, memory) = match pending.executable {
            PendingExecutable::Arena(ptr) => {
                // SAFETY: 调用方持有与原生执行相同的执行许可，产物尚未回收。
                let executable = unsafe { &*ptr };
                let table = self.recovery_cache.get_or_decode(executable)?;
                table.recover(
                    executable.isa(),
                    executable.target(),
                    pending.offset,
                    &pending.native,
                    saved,
                    recover_memory,
                )?
            }
            PendingExecutable::Single(ptr) => {
                // SAFETY: 单步暂存产物在本调用栈帧存活；不进入 Arena 恢复表缓存。
                let scratch = unsafe { &*ptr };
                let table = scratch.decode_recovery()?;
                table.recover(
                    scratch.isa(),
                    scratch.target(),
                    pending.offset,
                    &pending.native,
                    saved,
                    recover_memory,
                )?
            }
        };
        *saved = recovered;
        match pending.kind {
            RecoveryKind::Interrupt => Ok(None),
            RecoveryKind::Fault {
                signal,
                code,
                captured,
                native_address,
            } => {
                if let Some(kind) = soft_mmu_brk
                    && memory
                {
                    return Ok(Some(NativeOutcome::SoftMmuTrap {
                        kind,
                        guest_ea: pending.native.gpr[16],
                    }));
                }
                let in_alias_pool = alias_pool.is_some_and(|range| range.contains(&native_address));
                if signal == libc::SIGSEGV && memory && in_alias_pool {
                    return Ok(Some(NativeOutcome::AliasRetry));
                }
                if signal == libc::SIGBUS && memory && in_alias_pool {
                    if pending.executable.is_single_step() {
                        let guest_addr = (saved.soft_mmu_ea & !4095) | (native_address & 4095);
                        return match captured.with_fault_address(guest_addr) {
                            None => Err(SignalFailure::SignalInfo { signal, code }),
                            Some(captured) => Ok(Some(NativeOutcome::Stop(
                                crate::runtime::Stop::Fault(Fault::native(
                                    captured,
                                    pending.native.pc,
                                    pending.native.syndrome,
                                )),
                            ))),
                        };
                    }
                    return Ok(Some(NativeOutcome::AliasBusRetry));
                }
                let address = if memory && is_hw_memory_fault {
                    native_address.wrapping_sub(saved.window_base)
                } else {
                    saved.pc
                };
                match captured.with_fault_address(address) {
                    None => Err(SignalFailure::SignalInfo { signal, code }),
                    Some(_) if !memory && is_hw_memory_fault => Err(SignalFailure::Internal {
                        signal,
                        pc: pending.native.pc,
                    }),
                    Some(captured) => {
                        let fault =
                            Fault::native(captured, pending.native.pc, pending.native.syndrome);
                        match pending.executable {
                            PendingExecutable::Arena(ptr) => {
                                // SAFETY: 同上，Arena 产物在执行许可内不可变存活。
                                let exec = unsafe { &*ptr };
                                Ok(Some(NativeOutcome::NativeFault {
                                    fault,
                                    block_id: exec.id(),
                                    block_entry: exec.entry(),
                                    block_isa: exec.isa(),
                                    has_a64_exclusive: exec.has_a64_exclusive(),
                                    has_soft_mmu: exec.has_soft_mmu(),
                                }))
                            }
                            PendingExecutable::Single(_) => Ok(Some(NativeOutcome::Stop(
                                crate::runtime::Stop::Fault(fault),
                            ))),
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::Compiler,
        runtime::Arena,
        source::{Isa, Source},
        target::{A64Features, Target},
    };

    #[test]
    fn recovery_cache_promotes_hits_evicts_oldest_and_clears() {
        let features = A64Features::new(false, false);
        let target = Target::new(features, features).unwrap();
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap(),
            target,
        )
        .unwrap();
        let mut arena = Arena::new(1 << 20).unwrap();
        let mut cache = RecoveryCache::default();
        let mut handles = Vec::new();
        for _ in 0..=RecoveryCache::CAPACITY {
            handles.push(arena.publish(&artifact).unwrap());
        }
        // 填充到满额：handles[0] 在队尾。
        for handle in &handles[..RecoveryCache::CAPACITY] {
            cache.get_or_decode(handle).unwrap();
        }
        assert_eq!(cache.entries.len(), RecoveryCache::CAPACITY);
        assert_eq!(cache.entries.last().unwrap().0, handles[0].id());
        // 命中 handles[0] 提升到队首；handles[1] 成为最旧项。
        cache.get_or_decode(&handles[0]).unwrap();
        assert_eq!(cache.entries[0].0, handles[0].id());
        assert_eq!(cache.entries.last().unwrap().0, handles[1].id());
        // 插入第 CAPACITY+1 项，淘汰 handles[1]，保留 handles[0]。
        cache
            .get_or_decode(&handles[RecoveryCache::CAPACITY])
            .unwrap();
        assert_eq!(cache.entries.len(), RecoveryCache::CAPACITY);
        assert_eq!(cache.entries[0].0, handles[RecoveryCache::CAPACITY].id());
        assert!(cache.entries.iter().any(|(id, _)| *id == handles[0].id()));
        assert!(!cache.entries.iter().any(|(id, _)| *id == handles[1].id()));
        cache.clear();
        assert!(cache.entries.is_empty());
        assert_eq!(cache.entries.capacity(), 0);
    }
}
