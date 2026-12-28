//! 双映射代码区共享视图（`Mapping`）与跳转表/登记表只读视图（`Admissions`）。
use super::{Executable, JumpTables, MmapRegion, owners::Owners};
use crate::source::Isa;
use std::sync::{Arc, atomic::AtomicU64};

pub(in crate::runtime) struct Mapping {
    pub(in crate::runtime) write: MmapRegion,
    pub(in crate::runtime) execute: MmapRegion,
    pub(in crate::runtime) bytes: usize,
    pub(super) owners: Owners,
    /// 代码发布与整体回收的原子代际（初值 1）；执行线程读到变化时才在入场执行 ISB。
    pub(in crate::runtime) code_epoch: AtomicU64,
}

// SAFETY: 写视图只由唯一 Arena 在 &mut self 下访问，执行者只能观察已发布区间；
// 已发布的指令中仅常数出口分支槽按 ARMv8 B2.2.5 经原子写入与 DC CVAU/IC IVAU 改写，
// 原始数据槽经原子写入。Arc 保持两份映射活到最后一个执行者退出。
unsafe impl Send for Mapping {}
// SAFETY: 同上。
unsafe impl Sync for Mapping {}

/// 跳转表与产物登记表的共享视图：执行线程不取所有者的锁，就能找回生成码
/// 衔接时会到达的同一个产物。
pub(in crate::runtime) struct Admissions {
    pub(super) mapping: Arc<Mapping>,
    pub(super) tables: Arc<JumpTables>,
}

impl Admissions {
    pub(in crate::runtime) fn tables(&self) -> &Arc<JumpTables> {
        &self.tables
    }

    /// 跳转表中 (isa, pc) 当前准入产物的直接借用，避免热路径原子 Arc 计数操作。
    ///
    /// # Safety
    /// 调用方在整个返回引用存续期间持执行许可：撤销与回收的产物由所有者保留到写许可排空执行者之后。
    #[inline]
    pub(in crate::runtime) unsafe fn get_ref(&self, isa: Isa, pc: u64) -> Option<&Executable> {
        let entry = self.tables.get(isa, pc);
        if entry == 0 {
            return None;
        }
        // SAFETY: 见函数前提。
        let (executable, _) = unsafe { self.mapping.owner(entry) }?;
        Some(executable)
    }
}

impl Mapping {
    /// 写视图内偏移 `offset` 处的类型指针。
    ///
    /// # Safety
    /// 调用方保证 `offset` 在 `0..self.bytes` 内且满足 `T` 的对齐与长度要求。
    pub(super) unsafe fn write_ptr<T>(&self, offset: usize) -> *mut T {
        // SAFETY: 由调用方保证范围与对齐。
        unsafe { self.write.as_ptr().cast::<u8>().add(offset).cast() }
    }

    #[cfg(test)]
    pub(super) unsafe fn execute_ptr<T>(&self, offset: usize) -> *mut T {
        // SAFETY: 由调用方保证范围与对齐。
        unsafe { self.execute.as_ptr().cast::<u8>().add(offset).cast() }
    }

    /// 宿主 PC 所在的已发布产物及其代码内偏移。
    ///
    /// # Safety
    /// 调用方正在执行该产物（或持有其 Arc），因而登记的 Executable 仍存活。
    pub(in crate::runtime) unsafe fn owner(&self, pc: u64) -> Option<(&Executable, u32)> {
        let offset = usize::try_from(pc.checked_sub(self.execute.as_ptr() as u64)?).ok()?;
        if offset >= self.bytes {
            return None;
        }
        let owner = self.owners.find(offset)?;
        // SAFETY: 见函数前提；登记项只指向本映射中的产物。
        let executable = unsafe { &*owner.executable };
        let inside = offset - owner.start;
        (inside < executable.code_len()).then_some((executable, inside as u32))
    }
}
