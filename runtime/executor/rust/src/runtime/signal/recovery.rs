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

/// 判定 32 位 AArch64 指令字是否为会因非对齐触发 `SIGBUS/BUS_ADRALN` 的 x64 TSO 有序访存指令：
/// - `FEAT_LRCPC`：`LDAPRB`/`LDAPRH`/`LDAPR W`/`LDAPR X`（`0x38bf_c000`）
/// - ARMv8.0：`STLRB`/`STLRH`/`STLR W`/`STLR X`（`0x089f_fc00`）
/// - `FEAT_LRCPC2`：标量 `LDAPUR*`/`STLUR*`（`0x1900_0000`，mask `0x3f20_0c00`）
/// - `FEAT_LRCPC3`：SIMD&FP `LDAPUR`/`STLUR`（`0x1d00_0800`，mask `0x3f20_0c00`）
#[inline]
pub(super) const fn is_tso_ordered_load_store(word: u32) -> bool {
    (word & 0x3fff_fc00) == 0x38bf_c000
        || (word & 0x3fff_fc00) == 0x089f_fc00
        || (word & 0x3f20_0c00) == 0x1900_0000
        || (word & 0x3f20_0c00) == 0x1d00_0800
}

fn decode_tso_ordered_load_store(pc: u64) -> bool {
    if !pc.is_multiple_of(4) || pc == 0 {
        return false;
    }
    // SAFETY: `pc` 位于本次执行许可或线程私有单步暂存页的活代码段内，4 字节对齐可读。
    let word = unsafe { (pc as *const u32).read() };
    is_tso_ordered_load_store(word)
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
        let (recovered, memory, block_isa, tso_block) = match pending.executable {
            PendingExecutable::Arena(ptr) => {
                // SAFETY: 调用方持有与原生执行相同的执行许可，产物尚未回收。
                let executable = unsafe { &*ptr };
                let table = self.recovery_cache.get_or_decode(executable)?;
                let (recovered, memory) = table.recover(
                    executable.isa(),
                    executable.target(),
                    pending.offset,
                    &pending.native,
                    saved,
                    recover_memory,
                )?;
                let block = TsoUnalignedBlock {
                    block_id: executable.id(),
                    block_entry: executable.entry(),
                    block_isa: executable.isa(),
                };
                (recovered, memory, executable.isa(), Some(block))
            }
            PendingExecutable::Single(ptr) => {
                // SAFETY: 单步暂存产物在本调用栈帧存活；不进入 Arena 恢复表缓存。
                let scratch = unsafe { &*ptr };
                let table = scratch.decode_recovery()?;
                let (recovered, memory) = table.recover(
                    scratch.isa(),
                    scratch.target(),
                    pending.offset,
                    &pending.native,
                    saved,
                    recover_memory,
                )?;
                (recovered, memory, scratch.isa(), None)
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
                // 必须在 `in_alias_pool` 之前判定：ARMv8 Alignment Fault 优先级高于
                // Translation/Permission Fault；16 KiB AliasPool 场景若误走 `AliasBusRetry`，
                // 单步重编仍会发射 `LDAPR`/`STLR` 并二次 `SIGBUS` 误杀进程。
                if signal == libc::SIGBUS
                    && code == libc::BUS_ADRALN
                    && memory
                    && block_isa.is_x86_family()
                    && decode_tso_ordered_load_store(pending.native.pc)
                {
                    return Ok(Some(NativeOutcome::TsoUnaligned { block: tso_block }));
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

    #[test]
    fn tso_ordered_load_store_decoder_matches_exact_lrcpc_and_stlr_encodings() {
        let positives = [
            // FEAT_LRCPC: LDAPRB/LDAPRH/LDAPR W/LDAPR X [Xn]
            0x38bf_c000u32, // ldaprb w0, [x0]
            0x78bf_c021,    // ldaprh w1, [x1]
            0xb8bf_c042,    // ldapr w2, [x2]
            0xf8bf_c217,    // ldapr x23, [x16]
            // ARMv8.0: STLRB/STLRH/STLR W/STLR X [Xn]
            0x089f_fc00, // stlrb w0, [x0]
            0x489f_fc21, // stlrh w1, [x1]
            0x889f_fc42, // stlr w2, [x2]
            0xc89f_fe17, // stlr x23, [x16]
            // FEAT_LRCPC2: 标量 STLUR*/LDAPUR*（零扩展与符号扩展，正/负 simm9）
            0x1900_0000, // stlurb w0, [x0]
            0x191f_f217, // stlurb w23, [x16, #-1]
            0x5900_8217, // stlurh w23, [x16, #8]
            0x990f_f217, // stlur w23, [x16, #255]
            0xd910_0217, // stlur x23, [x16, #-256]
            0x1940_0000, // ldapurb w0, [x0]
            0x5940_4217, // ldapurh w23, [x16, #4]
            0x9940_0217, // ldapur w23, [x16]
            0xd95f_8217, // ldapur x23, [x16, #-8]
            0x1980_0000, // ldapursb x0, [x0]
            0x19c0_0000, // ldapursb w0, [x0]
            0x5980_0000, // ldapursh x0, [x0]
            0x59c0_0000, // ldapursh w0, [x0]
            0x9980_0000, // ldapursw x0, [x0]
            // FEAT_LRCPC3: SIMD&FP STLUR/LDAPUR（B/H/S/D/Q，正/负 simm9）
            0x1d00_0800, // stlur b0, [x0]
            0x5d00_0800, // stlur h0, [x0]
            0x9d00_0800, // stlur s0, [x0]
            0xdd00_0800, // stlur d0, [x0]
            0x1d80_0800, // stlur q0, [x0]
            0x1d9f_0a10, // stlur q16, [x16, #-16]
            0x1d40_0800, // ldapur b0, [x0]
            0x5d40_0800, // ldapur h0, [x0]
            0x9d40_0800, // ldapur s0, [x0]
            0xdd40_0800, // ldapur d0, [x0]
            0x1dc0_0800, // ldapur q0, [x0]
            0x1dd0_0a10, // ldapur q16, [x16, #-256]
        ];
        for word in positives {
            assert!(
                is_tso_ordered_load_store(word),
                "expected TSO ordered load/store match for {word:#010x}"
            );
        }

        let negatives = [
            0xf940_0200u32, // ldr x0, [x16]
            0xf900_0200,    // str x0, [x16]
            0xf840_0200,    // ldur x0, [x16]
            0xf800_0200,    // stur x0, [x16]
            0x3dc0_0200,    // ldr q0, [x16]
            0x3d80_0200,    // str q0, [x16]
            0x3cc0_0200,    // ldur q0, [x16]
            0x3c80_0200,    // stur q0, [x16]
            0xc8df_fc00,    // ldar x0, [x0]
            0x08df_fc00,    // ldarb w0, [x0]
            0xc85f_fc00,    // ldaxr x0, [x0]
            0xc801_fc00,    // stlxr w1, x0, [x0]
            0xc8ef_fc00,    // casal x15, x0, [x0]
            0x089f_7c00,    // stllrb w0, [x0]
            0xd503_3bbf,    // dmb ish
            0xd503_39bf,    // dmb ishld
            0x9100_0210,    // add x16, x16, #0
            0xd420_0000,    // brk #0
        ];
        for word in negatives {
            assert!(
                !is_tso_ordered_load_store(word),
                "unexpected TSO ordered load/store match for {word:#010x}"
            );
        }
    }
}
