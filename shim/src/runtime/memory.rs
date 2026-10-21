//! 执行地址空间、映射簿与原生预留区；Hosted 生命周期仍须接入。
mod address_space;
mod ledger;
mod reservation;

pub use address_space::{AddressSpace, Mapping, MappingError};
pub use reservation::{FixedError, Reservation};
