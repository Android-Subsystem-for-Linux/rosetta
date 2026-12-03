//! 跨产物原生衔接的索引：每种 ISA 一张跳转表，只保存入口地址，不拥有产物。
mod executable;
mod lookup;
mod table;

pub(super) use lookup::LookupCache;
pub use table::JumpTables;
