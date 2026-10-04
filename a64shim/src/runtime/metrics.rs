//! 只统计 Rust 运行时边界和冷操作。生成码、共享 ABI 和 Binder 不变。
#![forbid(unsafe_code)]

use std::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

#[derive(Default)]
pub(crate) struct Event {
    calls: AtomicU64,
    nanoseconds: AtomicU64,
}

impl Event {
    pub fn measure<T>(&self, operation: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = operation();
        self.nanoseconds.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        self.calls.fetch_add(1, Ordering::Relaxed);
        result
    }
}

impl fmt::Display for Event {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(output, "{{\"calls\":{},\"ns\":{}}}",
            self.calls.load(Ordering::Relaxed), self.nanoseconds.load(Ordering::Relaxed))
    }
}

#[derive(Default)]
pub(crate) struct Metrics {
    pub lookups: AtomicU64,
    pub lookup_hits: AtomicU64,
    pub dispatches: AtomicU64,
    pub checks: AtomicU64,
    pub source_pages: AtomicU64,
    pub native_scans: AtomicU64,
    pub fallback_scans: AtomicU64,
    pub changed_ranges: AtomicU64,
    pub disk_hits: AtomicU64,
    pub scans: Event,
    pub disk: Event,
    pub translate: Event,
    pub publish: Event,
}

impl fmt::Display for Metrics {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(output,
            "{{\"lookups\":{},\"lookup_hits\":{},\"dispatches\":{},\"source_checks\":{},\"source_pages\":{},\"native_scans\":{},\"fallback_scans\":{},\"changed_ranges\":{},\"disk_hits\":{},\"scans\":{},\"disk\":{},\"translate\":{},\"publish\":{}}}",
            self.lookups.load(Ordering::Relaxed), self.lookup_hits.load(Ordering::Relaxed),
            self.dispatches.load(Ordering::Relaxed), self.checks.load(Ordering::Relaxed),
            self.source_pages.load(Ordering::Relaxed), self.native_scans.load(Ordering::Relaxed),
            self.fallback_scans.load(Ordering::Relaxed), self.changed_ranges.load(Ordering::Relaxed),
            self.disk_hits.load(Ordering::Relaxed), self.scans, self.disk, self.translate, self.publish)
    }
}
