//! 执行地址空间的原生预留区；映射簿与 Hosted 生命周期仍须接入。
mod reservation;

pub use reservation::Reservation;
