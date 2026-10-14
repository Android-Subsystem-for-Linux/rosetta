//! 执行线程私有的分支目标缓存,常驻 EngineTlb 的固定页。
//!
//! `returns` 按调用顺序保存逻辑返回地址、SP 与原生续点；`targets`
//! 混合完整 guest PC 的低位和高位，直接映射到 canonical 入口。
//!
//! 表只缓存当前代码代号内有效的宿主地址。代码失效会递增代号,线程下一次
//! 从 Rust 进入 guest 前 [`BranchCache::synchronize`] 清空整张表;写闸保证
//! 失效期间没有线程正在执行翻译代码。命中总是核对完整 guest PC,表内容
//! 只影响性能。返回栈在每次 Rust 重新入场前清空，不随 task 搬运。
#![forbid(unsafe_code)]

use super::{GuestPc, HostAddress};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const INDEX_BITS: u32 = 10;
pub const FOLD_SHIFT: u32 = 10;
pub const SECOND_FOLD_SHIFT: u32 = 19;
pub const SLOTS: usize = 1 << INDEX_BITS;
pub const RETURN_FRAMES: usize = 128;
pub const TARGET_BYTES: usize = SLOTS * core::mem::size_of::<BranchHint>();
// EngineTlb 的前页之后是此结构。目标表须位于整体的 16 KiB 边界，
// 返回栈与深度仍在原生立即数寻址范围内；空隙不承担其他职责。
const TARGET_PADDING: usize =
    8192 - core::mem::size_of::<AtomicU64>() - core::mem::size_of::<AtomicU32>();

#[repr(C, align(32))]
pub struct ReturnFrame {
    pub sp: AtomicU64,
    padding: u64,
    pub pc: AtomicU64,
    pub native: AtomicU64,
}

impl ReturnFrame {
    const fn empty() -> Self {
        Self {
            sp: AtomicU64::new(0),
            padding: 0,
            pc: AtomicU64::new(0),
            native: AtomicU64::new(0),
        }
    }
}

#[repr(C)]
pub struct BranchHint {
    pub pc: AtomicU64,
    pub native: AtomicU64,
}

#[repr(C, align(4096))]
pub struct BranchCache {
    pub returns: [ReturnFrame; RETURN_FRAMES],
    generation: AtomicU64,
    /// 已使用字节数。生成码只在所属线程内读写，Rust 仅在原生执行之外重置。
    return_depth: AtomicU32,
    target_padding: [u8; TARGET_PADDING],
    pub targets: [BranchHint; SLOTS],
}

impl Default for BranchCache {
    fn default() -> Self {
        let cache = Self {
            returns: core::array::from_fn(|_| ReturnFrame::empty()),
            generation: AtomicU64::new(0),
            return_depth: AtomicU32::new(0),
            target_padding: [0; TARGET_PADDING],
            targets: core::array::from_fn(|_| BranchHint::empty()),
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
        ((pc ^ (pc >> FOLD_SHIFT) ^ (pc >> SECOND_FOLD_SHIFT)) as usize) & (SLOTS - 1)
    }

    /// 空槽的 PC 映射到相邻槽位,任何查到本槽的目标都不会与它相等,
    /// 翻译代码因此不需要额外判断空入口。
    const fn vacant(index: usize) -> u64 {
        // 小于 1024 的值在两次右移后均为零，故直接选择相邻下标。
        ((index + 1) & (SLOTS - 1)) as u64
    }

    pub fn clear(&self) {
        self.reset_returns();
        for (index, hint) in self.targets.iter().enumerate() {
            hint.native.store(0, Ordering::Relaxed);
            hint.pc.store(Self::vacant(index), Ordering::Relaxed);
        }
    }

    /// 深度为零时没有可用续点；无需遍历旧记录或增加每帧代号检查。
    pub fn reset_returns(&self) {
        self.return_depth.store(0, Ordering::Relaxed);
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
pub const RETURN_DEPTH: u32 = core::mem::offset_of!(BranchCache, return_depth) as u32;
pub const RETURN_FRAME_BYTES: u32 = core::mem::size_of::<ReturnFrame>() as u32;
pub const RETURN_BYTES: u32 = RETURN_FRAME_BYTES * RETURN_FRAMES as u32;
pub const RETURN_SP: u32 = core::mem::offset_of!(ReturnFrame, sp) as u32;
pub const RETURN_PC: u32 = core::mem::offset_of!(ReturnFrame, pc) as u32;
const _: () = {
    assert!(HINT_BYTES == 16);
    assert!(core::mem::offset_of!(BranchHint, pc) == 0);
    assert!(core::mem::offset_of!(BranchHint, native) == 8);
    assert!(RETURNS == 0 && TARGETS == 12288);
    assert!(TARGET_BYTES == 16384);
    assert!(RETURN_FRAME_BYTES == 32 && RETURN_BYTES == 4096);
    assert!(RETURN_SP == 0 && RETURN_PC == 16);
    assert!(core::mem::offset_of!(ReturnFrame, native) == RETURN_PC as usize + 8);
    assert!(core::mem::size_of::<BranchCache>() == 28672);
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
        cache.return_depth.store(128, Ordering::Relaxed);
        cache.synchronize(1);
        assert_eq!(cache.target(GuestPc(0x1000)), Some(HostAddress(0x2000)));
        cache.synchronize(2);
        assert_eq!(cache.target(GuestPc(0x1000)), None);
        assert_eq!(cache.return_depth.load(Ordering::Relaxed), 0);
        assert!(
            cache
                .targets
                .iter()
                .all(|hint| hint.native.load(Ordering::Relaxed) == 0)
        );
    }

    #[test]
    fn rust_reentry_discards_returns_without_evicting_indirect_targets() {
        let cache = BranchCache::default();
        cache.prepare_target(7, GuestPc(0x1000), HostAddress(0x2000));
        cache.return_depth.store(RETURN_BYTES, Ordering::Relaxed);
        cache.reset_returns();
        assert_eq!(cache.return_depth.load(Ordering::Relaxed), 0);
        assert_eq!(cache.target(GuestPc(0x1000)), Some(HostAddress(0x2000)));
    }

    #[test]
    fn mixed_index_separates_pages_and_preserves_full_tags() {
        let cache = BranchCache::default();
        for stride in [4096, 1 << 20] {
            let mut indexes = std::collections::BTreeSet::new();
            for index in 0..256 {
                let pc = GuestPc(0x1000000 + index * stride);
                assert!(indexes.insert(BranchCache::index(pc.0)));
                cache.prepare_target(1, pc, HostAddress(0x2000000 + index * 4));
            }
            for index in 0..256 {
                let pc = GuestPc(0x1000000 + index * stride);
                assert_eq!(cache.target(pc), Some(HostAddress(0x2000000 + index * 4)));
            }
            cache.clear();
        }
        let pc = GuestPc(0x10000);
        let collision = GuestPc(pc.0 ^ (1 << 40));
        assert_eq!(BranchCache::index(pc.0), BranchCache::index(collision.0));
        cache.prepare_target(1, pc, HostAddress(0x30000));
        assert_eq!(cache.target(collision), None);
        cache.prepare_target(1, collision, HostAddress(0x40000));
        assert_eq!(cache.target(pc), None);
        assert_eq!(cache.target(collision), Some(HostAddress(0x40000)));
    }
}
