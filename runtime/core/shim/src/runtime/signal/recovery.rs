//! 同步故障与控制中断的普通栈冷恢复及线程内小容量解码 LRU。
use super::*;
use crate::{backend::RecoveryTable, runtime::context::SignalContext};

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

    /// PC 所在的产物与偏移；不在本次代码区的已发布产物内时为 None。
    ///
    /// # Safety
    /// 当前线程正处于本次原生调用中，代码区内正在执行的产物仍被持有。
    pub(super) unsafe fn owner(&self, pc: u64) -> Option<(&Executable, u32)> {
        unsafe { (*self.mapping).owner(pc) }
    }
}

impl Registration {
    /// 在普通 Rust 栈上完成信号处理器捕获的故障或中断恢复。
    ///
    /// # Safety
    /// `pending.executable` 指向本次调用期间仍由 `Code` 持有的不可变 `Executable`。
    pub(super) unsafe fn finish_recovery(
        &mut self,
        pending: &PendingRecovery,
        saved: &mut Frame,
    ) -> Result<Option<Fault>, SignalFailure> {
        // SAFETY: 调用方持有与原生执行相同的执行许可，产物尚未回收。
        let executable = unsafe { &*pending.executable };
        let memory_fault = matches!(
            pending.kind,
            RecoveryKind::Fault {
                signal: libc::SIGSEGV | libc::SIGBUS,
                ..
            }
        );
        let table = self.recovery_cache.get_or_decode(executable)?;
        let (recovered, memory) = table.recover(
            executable.isa(),
            executable.target(),
            pending.offset,
            &pending.native,
            saved,
            memory_fault,
        )?;
        *saved = recovered;
        match pending.kind {
            RecoveryKind::Interrupt => Ok(None),
            RecoveryKind::Fault {
                signal,
                code,
                captured,
                native_address,
            } => {
                let address = if memory && memory_fault {
                    native_address.wrapping_sub(saved.window_base)
                } else {
                    saved.pc
                };
                match captured.with_fault_address(address) {
                    None => Err(SignalFailure::SignalInfo { signal, code }),
                    Some(_) if !memory && memory_fault => Err(SignalFailure::Internal {
                        signal,
                        pc: pending.native.pc,
                    }),
                    Some(captured) => Ok(Some(Fault::native(
                        captured,
                        pending.native.pc,
                        pending.native.syndrome,
                    ))),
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
