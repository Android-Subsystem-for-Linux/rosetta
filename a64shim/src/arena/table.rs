//! 两级稀疏 radix 表。入口槽只存原始代码地址,状态和契约放在旁路元数据。
#![forbid(unsafe_code)]

use super::mem::AtomicWords;
use crate::abi::{GuestPc, HostAddress};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub guest_bits: u8,
    pub root_bits: u8,
    pub leaf_bits: u8,
}

impl Geometry {
    pub fn for_capacity(capacity: u64) -> Result<Self, &'static str> {
        if capacity < 4096 || !capacity.is_power_of_two() {
            return Err("逻辑窗口须按二次幂配置");
        }
        let guest_bits = capacity.trailing_zeros() as u8;
        let index_bits = guest_bits - 2;
        let leaf_bits = index_bits.min(18);
        let root_bits = index_bits - leaf_bits;
        if root_bits > 24 {
            return Err("两级表的根区超出配置容量");
        }
        Ok(Self {
            guest_bits,
            root_bits,
            leaf_bits,
        })
    }
    pub fn root_entries(self) -> usize {
        1usize << self.root_bits
    }
    pub fn leaf_entries(self) -> usize {
        1usize << self.leaf_bits
    }
    pub fn split(self, pc: GuestPc) -> (usize, usize) {
        let index = pc.0 >> 2;
        (
            (index >> self.leaf_bits) as usize,
            (index & ((1u64 << self.leaf_bits) - 1)) as usize,
        )
    }
}

struct Leaf {
    entries: AtomicWords,
}

impl Leaf {
    fn new(entries: usize) -> Self {
        Self {
            entries: AtomicWords::zeroed(entries).expect("分配 radix 叶页"),
        }
    }
    fn address(&self) -> HostAddress {
        self.entries.address()
    }
}

/// 根和叶页在引擎存活期内不搬迁。冷路径持有 Arc,生成码读取同一原子槽。
pub struct JumpTable {
    geometry: Geometry,
    root: AtomicWords,
    // 静态出口及持久块重定位遇到窗口外目标时,读取此永久空槽。
    // 正常的既有零值派发路径随后上报真实逻辑 PC 的取指错误。
    miss: AtomicWords,
    leaves: RwLock<BTreeMap<usize, Arc<Leaf>>>,
}

impl JumpTable {
    pub fn new(capacity: u64) -> Result<Self, &'static str> {
        let geometry = Geometry::for_capacity(capacity)?;
        let root =
            AtomicWords::zeroed(geometry.root_entries()).map_err(|_| "分配 radix 根表失败")?;
        Ok(Self {
            geometry,
            root,
            miss: AtomicWords::zeroed(1).map_err(|_| "分配空入口槽失败")?,
            leaves: RwLock::new(BTreeMap::new()),
        })
    }
    pub fn geometry(&self) -> Geometry {
        self.geometry
    }
    pub fn address(&self) -> HostAddress {
        self.root.address()
    }

    fn valid_pc(&self, pc: GuestPc) -> bool {
        pc.0 & 3 == 0 && pc.0 < 1u64 << self.geometry.guest_bits
    }

    fn leaf(&self, index: usize, create: bool) -> Option<Arc<Leaf>> {
        if index >= self.root.words().len() {
            return None;
        }
        if let Some(leaf) = self.leaves.read().expect("radix 页表损坏").get(&index) {
            return Some(Arc::clone(leaf));
        }
        if !create {
            return None;
        }
        let mut leaves = self.leaves.write().expect("radix 页表损坏");
        let leaf = leaves.entry(index).or_insert_with(|| {
            let leaf = Arc::new(Leaf::new(self.geometry.leaf_entries()));
            self.root.words()[index].store(leaf.address().0, Ordering::Release);
            leaf
        });
        Some(Arc::clone(leaf))
    }

    pub fn lookup(&self, pc: GuestPc) -> Option<HostAddress> {
        if !self.valid_pc(pc) {
            return None;
        }
        let (root, index) = self.geometry.split(pc);
        let value = self.leaf(root, false)?.entries.words()[index].load(Ordering::Acquire);
        (value != 0).then_some(HostAddress(value))
    }

    pub fn slot_address(&self, pc: GuestPc) -> Option<HostAddress> {
        if !self.valid_pc(pc) {
            return Some(self.miss.address());
        }
        let (root, index) = self.geometry.split(pc);
        let leaf = self.leaf(root, true)?;
        Some(HostAddress(
            (&leaf.entries.words()[index] as *const AtomicU64) as usize as u64,
        ))
    }

    pub fn publish(
        &self,
        pc: GuestPc,
        expected: Option<HostAddress>,
        entry: HostAddress,
    ) -> Result<(), Option<HostAddress>> {
        if !self.valid_pc(pc) {
            return Err(None);
        }
        let (root, index) = self.geometry.split(pc);
        let Some(leaf) = self.leaf(root, true) else {
            return Err(None);
        };
        leaf.entries.words()[index]
            .compare_exchange(
                expected.map_or(0, |v| v.0),
                entry.0,
                Ordering::Release,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|value| (value != 0).then_some(HostAddress(value)))
    }

    pub fn invalidate(&self, pc: GuestPc) -> Option<HostAddress> {
        if !self.valid_pc(pc) {
            return None;
        }
        let (root, index) = self.geometry.split(pc);
        let old = self.leaf(root, false)?.entries.words()[index].swap(0, Ordering::AcqRel);
        (old != 0).then_some(HostAddress(old))
    }

    pub fn allocated_leaves(&self) -> usize {
        self.leaves.read().expect("radix 页表损坏").len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_targets_use_a_stable_empty_slot_without_aliasing_valid_code() {
        let table = JumpTable::new(4096).unwrap();
        let pc = GuestPc(4);
        table.publish(pc, None, HostAddress(0x1000)).unwrap();
        let invalid = [GuestPc(5), GuestPc(4096), GuestPc(u64::MAX - 3)];
        let empty = table.slot_address(invalid[0]).unwrap();
        for pc in invalid {
            assert_eq!(table.lookup(pc), None);
            assert_eq!(table.slot_address(pc), Some(empty));
            assert_eq!(table.publish(pc, None, HostAddress(0x2000)), Err(None));
            assert_eq!(table.invalidate(pc), None);
        }
        assert_eq!(table.lookup(pc), Some(HostAddress(0x1000)));
        assert_eq!(table.miss.words()[0].load(Ordering::Acquire), 0);
        assert_eq!(table.allocated_leaves(), 1);
    }
}
