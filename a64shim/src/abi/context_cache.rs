//! task 所属的入口提示。上下文移到另一条原生线程时,提示仍属原 task;
//! 它只缓存 canonical 入口,不增加或更改上游 ThreadContext ABI。
#![forbid(unsafe_code)]

use super::{GuestPc, HostAddress};
use core::sync::atomic::{AtomicU64, Ordering};

pub const WAYS: usize = 4;

#[repr(C)]
pub struct EntryHint {
    pub pc: AtomicU64,
    pub native: AtomicU64,
}

#[repr(C, align(64))]
pub struct ContextCache {
    pub entries: [EntryHint; WAYS],
    generation: AtomicU64,
    pub call_return: EntryHint,
    replacement: AtomicU64,
}

impl Default for ContextCache {
    fn default() -> Self {
        Self {
            entries: core::array::from_fn(|_| EntryHint {
                pc: AtomicU64::new(0),
                native: AtomicU64::new(0),
            }),
            generation: AtomicU64::new(0),
            call_return: EntryHint {
                pc: AtomicU64::new(0),
                native: AtomicU64::new(0),
            },
            replacement: AtomicU64::new(0),
        }
    }
}

impl ContextCache {
    /// 在执行闸读侧、该 task 的唯一队列所有者上调用。生成码也只在
    /// 这一所有权期间读它;失效后的首次入场先撤掉全部陈旧提示。
    pub fn synchronize(&self, generation: u64) {
        if self.generation.load(Ordering::Relaxed) != generation {
            self.clear();
            self.generation.store(generation, Ordering::Relaxed);
        }
    }
    pub fn prepare(&self, generation: u64, pc: GuestPc, native: HostAddress) {
        self.synchronize(generation);
        assert_ne!(native.0, 0, "入口提示不能发布空代码地址");
        let mut previous = (pc.0, native.0);
        for entry in &self.entries {
            let old = (
                entry.pc.load(Ordering::Relaxed),
                entry.native.load(Ordering::Relaxed),
            );
            entry.native.store(previous.1, Ordering::Relaxed);
            entry.pc.store(previous.0, Ordering::Relaxed);
            if old.0 == pc.0 && old.1 == native.0 {
                break;
            }
            previous = old;
        }
        // 下一次生成码补填从首槽开始，避免冷入口占据最短命中路径。
        self.replacement.store((WAYS - 1) as u64, Ordering::Relaxed);
    }
    pub fn clear(&self) {
        self.replacement.store(0, Ordering::Relaxed);
        self.call_return.pc.store(0, Ordering::Relaxed);
        self.call_return.native.store(0, Ordering::Relaxed);
        for entry in &self.entries {
            entry.native.store(0, Ordering::Relaxed);
            entry.pc.store(0, Ordering::Relaxed);
        }
    }
    pub fn address(&self) -> HostAddress {
        HostAddress(self as *const Self as u64)
    }
}

pub const ENTRY_BYTES: u32 = core::mem::size_of::<EntryHint>() as u32;
pub const PC: u32 = core::mem::offset_of!(EntryHint, pc) as u32;
pub const NATIVE: u32 = core::mem::offset_of!(EntryHint, native) as u32;
const _: () = {
    assert!(ENTRY_BYTES == 16);
    assert!(PC == 0 && NATIVE == 8);
};

// 与其他 task 提示一样,保存当前执行代号保护的 canonical 代码入口。
// 暂停/映射失效后的首次入场先清空;不携带到上游共享现场中。
pub const RETURN_PC: u32 = core::mem::offset_of!(ContextCache, call_return) as u32 + PC;
pub const RETURN_ENTRY: u32 = core::mem::offset_of!(ContextCache, call_return) as u32 + NATIVE;
pub const REPLACEMENT: u32 = core::mem::offset_of!(ContextCache, replacement) as u32;
const _: () = {
    assert!(WAYS.is_power_of_two());
    assert!(core::mem::size_of::<ContextCache>() == 128);
};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_replaced_generation_drops_every_native_pointer() {
        let cache = ContextCache::default();
        cache.prepare(1, GuestPc(0x1000), HostAddress(0x2000));
        cache.prepare(1, GuestPc(0x1010), HostAddress(0x2010));
        cache.call_return.pc.store(0x1010, Ordering::Relaxed);
        cache.call_return.native.store(0x2010, Ordering::Relaxed);
        cache.replacement.store(3, Ordering::Relaxed);
        cache.synchronize(2);
        assert_eq!(cache.replacement.load(Ordering::Relaxed), 0);
        assert_eq!(cache.call_return.native.load(Ordering::Relaxed), 0);
        assert!(
            cache
                .entries
                .iter()
                .all(|entry| entry.native.load(Ordering::Relaxed) == 0)
        );
        // 逻辑 PC=0 是合法目标,空提示由 native=0 判断。
        cache.prepare(2, GuestPc(0), HostAddress(0x3000));
        assert_eq!(cache.entries[0].native.load(Ordering::Relaxed), 0x3000);
    }
    #[test]
    fn migration_keeps_the_task_hints_and_refreshes_mru() {
        let cache = ContextCache::default();
        for pc in 1..=4 {
            cache.prepare(5, GuestPc(pc * 4), HostAddress(pc * 16));
        }
        cache.prepare(5, GuestPc(8), HostAddress(32));
        let pcs: Vec<_> = cache
            .entries
            .iter()
            .map(|entry| entry.pc.load(Ordering::Relaxed))
            .collect();
        assert_eq!(pcs, [8, 16, 12, 4]);
        cache.synchronize(5);
        assert_eq!(cache.entries[0].native.load(Ordering::Relaxed), 32);
    }
}
