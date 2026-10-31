use super::NativeEntry;
use crate::runtime::Executable;
use std::sync::{
    Arc,
    atomic::{AtomicPtr, AtomicU64, Ordering},
};

/// 同一 Code 的有界加速索引，不拥有目标 Arc，也不是完整产物目录。
#[repr(C)]
pub struct NativeCache {
    epoch: AtomicU64,
    slots: [AtomicPtr<NativeEntry>; NativeCache::SLOT_COUNT * 2],
}

impl Default for NativeCache {
    fn default() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            slots: [const { AtomicPtr::new(std::ptr::null_mut()) }; Self::SLOT_COUNT * 2],
        }
    }
}

impl NativeCache {
    pub(crate) const EPOCH: usize = core::mem::offset_of!(Self, epoch);
    #[cfg(test)]
    pub(crate) const SLOTS: usize = core::mem::offset_of!(Self, slots);
    /// 槽号是 guest PC 的 [2, 2 + SLOT_BITS) 位；会话戳表使用同一槽号。
    pub(crate) const SLOT_BITS: usize = 10;
    pub(crate) const SLOT_COUNT: usize = 1 << Self::SLOT_BITS;

    pub(crate) fn publication_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// 仅在同一 Code 冷锁内、Arena 完成真实新机器码发布后调用。
    pub(in crate::runtime) fn record_publication(&self) {
        // 每次发布至多加一；u64 在进程期内不会回绕。
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// # Safety
    /// executable 的 Arc 地址稳定，目录所有者持有它到所有读者退出且清槽；
    /// Hosted 中该 owner 唯一归对应 Code.entries。来源/映射权限已验证，
    /// 任意读者的执行许可结束前不得删除 owner。槽碰撞不释放旧 owner。
    pub(in crate::runtime) unsafe fn admit(&self, executable: &Arc<Executable>) {
        if executable.artifact().chain_offset().is_none() {
            return;
        }
        self.slots[Self::index(executable)].store(executable.native_entry(), Ordering::Release);
    }

    fn index(executable: &Executable) -> usize {
        Self::slot(executable.native.guest_pc)
            + if executable.artifact().source().isa() == crate::source::Isa::X64 {
                Self::SLOT_COUNT
            } else {
                0
            }
    }

    pub(in crate::runtime) fn slots_for(&self, isa: crate::source::Isa) -> *mut NativeEntry {
        let offset = if isa == crate::source::Isa::X64 {
            Self::SLOT_COUNT
        } else {
            0
        };
        // SAFETY: 两个槽区各含 SLOT_COUNT 项，offset 只取 0 或 SLOT_COUNT。
        unsafe {
            self.slots
                .as_ptr()
                .add(offset)
                .cast::<NativeEntry>()
                .cast_mut()
        }
    }

    pub(in crate::runtime) fn slot(pc: u64) -> usize {
        ((pc >> 2) as usize) & (Self::SLOT_COUNT - 1)
    }

    /// 只撤下仍指向该产物的槽；槽已被同号新产物占用时保持不动。读者可能刚
    /// 读到旧头部，因此 owner 须保留到所有执行线程离开原生代码之后。
    pub(in crate::runtime) fn revoke(&self, executable: &Executable) {
        // 失败只说明槽已属于另一产物，无需处理。
        let _ = self.slots[Self::index(executable)].compare_exchange(
            executable.native_entry(),
            std::ptr::null_mut(),
            Ordering::Release,
            Ordering::Relaxed,
        );
    }

    /// 整体回收路径先清槽，再释放 entries 的 owner；不改变发布 epoch。
    pub(in crate::runtime) fn clear(&self) {
        for slot in &self.slots {
            slot.store(std::ptr::null_mut(), Ordering::Relaxed);
        }
    }
}
