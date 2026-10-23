//! 原生分派只读目录头；真实所有权仍在 Hosted Code.entries。
mod cache;
mod executable;
mod session;

pub use cache::NativeCache;
pub(in crate::runtime) use session::NativeSession;

#[repr(C)]
pub(crate) struct NativeEntry {
    pub(crate) guest_pc: u64,
    pub(crate) chain_pc: u64,
    pub(crate) segments: *const NativeSegment,
    pub(crate) count: usize,
}

impl NativeEntry {
    pub(crate) const PC: usize = core::mem::offset_of!(Self, guest_pc);
    pub(crate) const CHAIN_PC: usize = core::mem::offset_of!(Self, chain_pc);
    pub(crate) const SEGMENTS: usize = core::mem::offset_of!(Self, segments);
    pub(crate) const COUNT: usize = core::mem::offset_of!(Self, count);
}

#[repr(C)]
pub(crate) struct NativeSegment {
    pub(crate) start: u64,
    pub(crate) expected: *const u8,
    pub(crate) length: usize,
}

impl NativeSegment {
    pub(crate) const START: usize = core::mem::offset_of!(Self, start);
    pub(crate) const EXPECTED: usize = core::mem::offset_of!(Self, expected);
    pub(crate) const LENGTH: usize = core::mem::offset_of!(Self, length);
    pub(crate) const SIZE: usize = core::mem::size_of::<Self>();
}
