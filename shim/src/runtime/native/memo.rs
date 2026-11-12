//! bridge 往返的每线程表项备忘。

/// `shim_bridge` 的两组直接映射项：调用段按 A64 目标，返回段按 x64 续点。每项为
/// `{pc, 入口, 代际, 0}`，只由所属执行线程在 bridge 汇编内读写；代际等于
/// Frame.generation 当前值才沿用入口（见 [`super::JumpTables`] 的代际），所以备忘
/// 不持有产物，也不需要随准入或撤销更新。表项分散在很大的叶上，bridge 往返的
/// 两次查表常常缺 TLB 和 L1；备忘把常用目标集中在一个线程私有的小块里。
#[repr(C, align(64))]
pub(in crate::runtime) struct BridgeMemo([[[u64; 4]; BridgeMemo::ENTRIES]; 2]);

impl BridgeMemo {
    pub(in crate::runtime) const ENTRIES: usize = 64;
    /// 每项字节数与一组的字节数；汇编按它们索引。
    pub(in crate::runtime) const ENTRY_SIZE: usize = 32;
    pub(in crate::runtime) const SIDE_SIZE: usize = Self::ENTRIES * Self::ENTRY_SIZE;

    /// 全为 0：代际从 1 起，空项不会命中。
    pub(in crate::runtime) fn new() -> Box<std::cell::UnsafeCell<Self>> {
        Box::new(std::cell::UnsafeCell::new(Self(
            [[[0; 4]; Self::ENTRIES]; 2],
        )))
    }
}

const _: () = assert!(BridgeMemo::ENTRIES.is_power_of_two());
const _: () = assert!(size_of::<[u64; 4]>() == BridgeMemo::ENTRY_SIZE);
// 汇编以 ADD 的 12 位立即数跳到返回段。
const _: () = assert!(BridgeMemo::SIDE_SIZE < 4096);
