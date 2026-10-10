//! 执行线程私有的分支目标缓存,常驻 EngineTlb 的固定页。
//!
//! 两张直接映射表都按 guest PC 的第 [2, 2 + INDEX_BITS) 位取槽:
//!
//! - `returns`:guest 返回地址 → 调用点之后的宿主落点。调用点用宿主 `BL`
//!   进入被调者,返回点用宿主 `RET` 回到落点,硬件返回栈因此按真实调用
//!   关系预测;guest LR 始终保持逻辑值。
//! - `targets`:间接跳转目标 → canonical 块入口。
//!
//! 表只缓存当前代码代号内有效的宿主地址。代码失效会递增代号,线程下一次
//! 从 Rust 进入 guest 前 [`BranchCache::synchronize`] 清空整张表;写闸保证
//! 失效期间没有线程正在执行翻译代码。命中总是核对完整 guest PC,表内容
//! 只影响性能,不影响正确性,因此 task 在线程间迁移时无需搬运。
#![forbid(unsafe_code)]

use super::{GuestPc, HostAddress};
use core::sync::atomic::{AtomicU64, Ordering};

pub const INDEX_BITS: u32 = 8;
pub const SLOTS: usize = 1 << INDEX_BITS;

#[repr(C)]
pub struct BranchHint {
    pub pc: AtomicU64,
    pub native: AtomicU64,
}

#[repr(C, align(4096))]
pub struct BranchCache {
    pub returns: [BranchHint; SLOTS],
    pub targets: [BranchHint; SLOTS],
    generation: AtomicU64,
}

impl Default for BranchCache {
    fn default() -> Self {
        let cache = Self {
            returns: core::array::from_fn(|_| BranchHint::empty()),
            targets: core::array::from_fn(|_| BranchHint::empty()),
            generation: AtomicU64::new(0),
        };
        cache.clear();
        cache
    }
}

impl BranchHint {
    const fn empty() -> Self {
        Self {
            pc: AtomicU64::new(0),
            native: AtomicU64::new(0),
        }
    }
}

impl BranchCache {
    pub const fn index(pc: u64) -> usize {
        ((pc >> 2) as usize) & (SLOTS - 1)
    }

    /// 空槽的 PC 映射到相邻槽位,任何查到本槽的目标都不会与它相等,
    /// 翻译代码因此不需要额外判断空入口。
    const fn vacant(index: usize) -> u64 {
        (((index + 1) & (SLOTS - 1)) as u64) << 2
    }

    pub fn clear(&self) {
        for table in [&self.returns, &self.targets] {
            for (index, hint) in table.iter().enumerate() {
                hint.native.store(0, Ordering::Relaxed);
                hint.pc.store(Self::vacant(index), Ordering::Relaxed);
            }
        }
    }

    /// 只在本线程不执行翻译代码时调用;代号变化后撤掉全部宿主地址。
    pub fn synchronize(&self, generation: u64) {
        if self.generation.load(Ordering::Relaxed) != generation {
            self.clear();
            self.generation.store(generation, Ordering::Relaxed);
        }
    }

    /// 冷路径已确认的 canonical 入口预先放入间接跳转表。
    pub fn prepare_target(&self, generation: u64, pc: GuestPc, native: HostAddress) {
        self.synchronize(generation);
        assert_ne!(native.0, 0, "分支提示不能发布空代码地址");
        let hint = &self.targets[Self::index(pc.0)];
        hint.native.store(native.0, Ordering::Relaxed);
        hint.pc.store(pc.0, Ordering::Relaxed);
    }

    pub fn target(&self, pc: GuestPc) -> Option<HostAddress> {
        let hint = &self.targets[Self::index(pc.0)];
        (hint.pc.load(Ordering::Relaxed) == pc.0)
            .then(|| HostAddress(hint.native.load(Ordering::Relaxed)))
    }
}

pub const HINT_BYTES: u32 = core::mem::size_of::<BranchHint>() as u32;
pub const RETURNS: u32 = core::mem::offset_of!(BranchCache, returns) as u32;
pub const TARGETS: u32 = core::mem::offset_of!(BranchCache, targets) as u32;
const _: () = {
    assert!(HINT_BYTES == 16);
    assert!(core::mem::offset_of!(BranchHint, pc) == 0);
    assert!(core::mem::offset_of!(BranchHint, native) == 8);
    assert!(RETURNS == 0 && TARGETS == 4096);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vacant_slots_never_match_a_target_that_indexes_them() {
        let cache = BranchCache::default();
        for index in 0..SLOTS {
            let vacant = cache.targets[index].pc.load(Ordering::Relaxed);
            assert_ne!(BranchCache::index(vacant), index);
            assert_eq!(cache.target(GuestPc(vacant)), None);
        }
        // 逻辑 PC 0 是合法目标:空表时不命中,发布后命中。
        assert_eq!(cache.target(GuestPc(0)), None);
        cache.prepare_target(0, GuestPc(0), HostAddress(0x3000));
        assert_eq!(cache.target(GuestPc(0)), Some(HostAddress(0x3000)));
    }

    #[test]
    fn a_new_generation_drops_every_native_address() {
        let cache = BranchCache::default();
        cache.prepare_target(1, GuestPc(0x1000), HostAddress(0x2000));
        cache.returns[3].native.store(0x2010, Ordering::Relaxed);
        cache.synchronize(1);
        assert_eq!(cache.target(GuestPc(0x1000)), Some(HostAddress(0x2000)));
        cache.synchronize(2);
        assert_eq!(cache.target(GuestPc(0x1000)), None);
        assert!(
            cache
                .returns
                .iter()
                .chain(&cache.targets)
                .all(|hint| hint.native.load(Ordering::Relaxed) == 0)
        );
    }
}
