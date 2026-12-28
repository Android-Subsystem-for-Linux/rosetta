//! 执行地址空间、映射簿、原生预留区与 16 KiB 子页虚拟化（平坦 4 KiB PTE + AliasPool）。
mod address_space;
pub(in crate::runtime) mod alias_pool;
mod ledger;
mod reservation;
pub(in crate::runtime) mod subpage;

pub(in crate::runtime) use address_space::AliasResolution;
pub use address_space::{AddressSpace, Mapping, MappingError};
pub use reservation::{FixedError, Reservation};
