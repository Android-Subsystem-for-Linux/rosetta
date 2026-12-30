//! Shared Rust foundation primitives for ASL host and guest crates:
//! - [`sync`]: zero-dependency, `#![forbid(unsafe_code)]` unpoisoning synchronization helpers
//!   shared by both host and guest crates.
//! - [`sys`]: lightweight Android/Bionic host system primitives (properties, cached API level,
//!   Bionic allocator page purging, and Linux kernel TID), zero-dependency no-op on non-Android.

#[forbid(unsafe_code)]
pub mod sync;
pub mod sys;
