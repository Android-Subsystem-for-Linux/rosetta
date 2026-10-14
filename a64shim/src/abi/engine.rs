//! 原生边界的线程私有状态。布局同时提供给纯翻译器和汇编入口。
#![forbid(unsafe_code)]

use super::{GuestImage, HostAddress, ThreadHandle, branch_cache::BranchCache};
use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicU32, AtomicU64},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[repr(C, align(16))]
pub struct VectorSpills(pub [UnsafeCell<[u8; 16]>; 4]);

/// x28 在翻译代码中常驻此地址,guest x28 有自己的逻辑保存槽。所有在
/// 4 KiB 之内的字段可用 12 位立即数偏移直接访问。
/// 不依赖 bionic 私有 TLS 布局;硬件 TPIDR_EL0 始终由宿主拥有。
#[repr(C, align(16384))]
pub struct EngineTlb {
    pub image: UnsafeCell<GuestImage>,
    pub spills: [UnsafeCell<u64>; 31],
    pub host_sp: UnsafeCell<u64>,
    pub host_x18: u64,
    pub interrupt: AtomicU64,
    pub requested_pc: AtomicU64,
    pub resume_native: AtomicU64,
    pub window_base: u64,
    pub window_capacity: u64,
    pub jump_root: u64,
    pub boundary_kind: AtomicU32,
    pub context_id: AtomicU32,
    pub handle: ThreadHandle,
    pub pending: AtomicU32,
    pub in_guest: AtomicU32,
    pub current_context: AtomicU64,
    pub engine: u64,
    pub pin_value: UnsafeCell<u64>,
    pub requested_contract: AtomicU32,
    pub reserved: u32,
    pub cpu_flags: u64,
    pub signal_info: UnsafeCell<[u8; 128]>,
    pub fault_error: AtomicU64,
    pub fault_signo: AtomicU32,
    pub fault_padding: u32,
    pub vector_spills: VectorSpills,
    pub code_sync_request: AtomicU64,
    pub code_sync_ack: AtomicU64,
    pub syscall_hook: AtomicU64,
    pub syscall_data: AtomicU64,
    pub code_write_fault: AtomicU32,
    /// 间接跳转慢路径补填目标表时暂存宿主入口。
    pub indirect_native: AtomicU64,
    pub profile_identity: AtomicU64,
    pub profile_resume: AtomicU64,
    pub profile_index: AtomicU32,
    pub profile_values: [UnsafeCell<u64>; 2],
    pub profile_roots: [AtomicU64; PROFILE_PAGE_LIMIT],
    pub profile_pages: UnsafeCell<Option<ProfilePages>>,
    /// 按页对齐,翻译代码以 `add xN, x28, #页, lsl #12` 定位。
    pub branches: BranchCache,
}

impl EngineTlb {
    pub fn new(
        window_base: u64,
        window_capacity: u64,
        jump_root: HostAddress,
        handle: ThreadHandle,
        host_x18: u64,
    ) -> Self {
        Self {
            image: UnsafeCell::new(GuestImage::default()),
            spills: core::array::from_fn(|_| UnsafeCell::new(0)),
            host_sp: UnsafeCell::new(0),
            host_x18,
            interrupt: AtomicU64::new(0),
            requested_pc: AtomicU64::new(0),
            resume_native: AtomicU64::new(0),
            window_base,
            window_capacity,
            jump_root: jump_root.0,
            boundary_kind: AtomicU32::new(0),
            context_id: AtomicU32::new(u32::MAX),
            handle,
            pending: AtomicU32::new(0),
            in_guest: AtomicU32::new(0),
            current_context: AtomicU64::new(0),
            engine: 0,
            pin_value: UnsafeCell::new(0),
            requested_contract: AtomicU32::new(0),
            reserved: 0,
            cpu_flags: 0,
            signal_info: UnsafeCell::new([0; 128]),
            fault_error: AtomicU64::new(0),
            fault_signo: AtomicU32::new(0),
            fault_padding: 0,
            vector_spills: VectorSpills(core::array::from_fn(|_| UnsafeCell::new([0; 16]))),
            code_sync_request: AtomicU64::new(0),
            code_sync_ack: AtomicU64::new(0),
            syscall_hook: AtomicU64::new(0),
            syscall_data: AtomicU64::new(0),
            code_write_fault: AtomicU32::new(0),
            indirect_native: AtomicU64::new(0),
            profile_identity: AtomicU64::new(0),
            profile_resume: AtomicU64::new(0),
            profile_index: AtomicU32::new(0),
            profile_values: core::array::from_fn(|_| UnsafeCell::new(0)),
            profile_roots: core::array::from_fn(|_| AtomicU64::new(0)),
            profile_pages: UnsafeCell::new(None),
            branches: BranchCache::default(),
        }
    }
    pub fn image_address(&self) -> HostAddress {
        HostAddress(self.image.get() as u64)
    }
}

pub const IMAGE: u32 = core::mem::offset_of!(EngineTlb, image) as u32;
pub const SPILLS: u32 = core::mem::offset_of!(EngineTlb, spills) as u32;
pub const HOST_SP: u32 = core::mem::offset_of!(EngineTlb, host_sp) as u32;
pub const HOST_X18: u32 = core::mem::offset_of!(EngineTlb, host_x18) as u32;
pub const INTERRUPT: u32 = core::mem::offset_of!(EngineTlb, interrupt) as u32;
pub const REQUESTED_PC: u32 = core::mem::offset_of!(EngineTlb, requested_pc) as u32;
pub const RESUME_NATIVE: u32 = core::mem::offset_of!(EngineTlb, resume_native) as u32;
pub const WINDOW_BASE: u32 = core::mem::offset_of!(EngineTlb, window_base) as u32;
pub const JUMP_ROOT: u32 = core::mem::offset_of!(EngineTlb, jump_root) as u32;
pub const BOUNDARY_KIND: u32 = core::mem::offset_of!(EngineTlb, boundary_kind) as u32;
pub const PENDING: u32 = core::mem::offset_of!(EngineTlb, pending) as u32;
pub const IN_GUEST: u32 = core::mem::offset_of!(EngineTlb, in_guest) as u32;
pub const CURRENT: u32 = core::mem::offset_of!(EngineTlb, current_context) as u32;
pub const ENGINE: u32 = core::mem::offset_of!(EngineTlb, engine) as u32;
pub const PIN: u32 = core::mem::offset_of!(EngineTlb, pin_value) as u32;
pub const CONTRACT: u32 = core::mem::offset_of!(EngineTlb, requested_contract) as u32;
pub const CPU_FLAGS: u32 = core::mem::offset_of!(EngineTlb, cpu_flags) as u32;
pub const CPU_DIT: u64 = 1;
pub const SYSCALL_HOOK: u32 = core::mem::offset_of!(EngineTlb, syscall_hook) as u32;
pub const SYSCALL_DATA: u32 = core::mem::offset_of!(EngineTlb, syscall_data) as u32;

pub const fn home(reg: u8) -> u32 {
    IMAGE + reg as u32 * 8
}
pub const fn spill(reg: u8) -> u32 {
    SPILLS + reg as u32 * 8
}

const _: () = {
    assert!(IMAGE == 0);
    assert!(SPILLS == 816);
    assert!(ENGINE < 4096);
    assert!(HOST_SP == 1064);
};

pub const INDIRECT_NATIVE: u32 = core::mem::offset_of!(EngineTlb, indirect_native) as u32;
pub const BRANCHES: u32 = core::mem::offset_of!(EngineTlb, branches) as u32;
/// 返回栈与间接跳转表相对 x28 的页号。
pub const RETURN_PAGE: u32 = (BRANCHES + super::branch_cache::RETURNS) / 4096;
pub const TARGET_PAGE: u32 = (BRANCHES + super::branch_cache::TARGETS) / 4096;
pub const RETURN_DEPTH: u32 = BRANCHES + super::branch_cache::RETURN_DEPTH;
const _: () = {
    assert!(BRANCHES.is_multiple_of(4096));
    assert!(RETURN_PAGE == 1 && TARGET_PAGE == 4);
    assert!(RETURN_DEPTH.is_multiple_of(4) && RETURN_DEPTH < 16384);
    assert!(core::mem::size_of::<EngineTlb>() == 32768);
    assert!(core::mem::align_of::<EngineTlb>() == super::branch_cache::TARGET_BYTES);
    assert!((TARGET_PAGE * 4096) as usize == super::branch_cache::TARGET_BYTES);
};

pub const VECTOR_SPILLS: u32 = core::mem::offset_of!(EngineTlb, vector_spills) as u32;
const _: () = assert!(VECTOR_SPILLS.is_multiple_of(16));

/// 线程私有的有限采样；原生 helper 只在当前线程执行时写入。
#[repr(C)]
#[derive(Default)]
pub struct ProfileSlot {
    pub identity: AtomicU64,
    pub target: AtomicU64,
    pub samples: AtomicU32,
    pub hits: AtomicU32,
    pub reserved: AtomicU64,
}
pub const PROFILE_IDENTITY: u32 = core::mem::offset_of!(EngineTlb, profile_identity) as u32;
pub const PROFILE_RESUME: u32 = core::mem::offset_of!(EngineTlb, profile_resume) as u32;
pub const PROFILE_VALUES: u32 = core::mem::offset_of!(EngineTlb, profile_values) as u32;
pub const PROFILE_INDEX: u32 = core::mem::offset_of!(EngineTlb, profile_index) as u32;
pub const PROFILE_ROOTS: u32 = core::mem::offset_of!(EngineTlb, profile_roots) as u32;
pub const PROFILE_PAGE_SLOTS: usize = 128;
pub const PROFILE_PAGE_LIMIT: usize = 256;
pub const PROFILE_TOTAL_PAGES: usize = 2048;

/// 只由拥有 TLB 的线程在原生执行之外管理；叶页直到线程关闭都不移动。
pub struct ProfilePages {
    pub pages: BTreeMap<usize, Box<[ProfileSlot; PROFILE_PAGE_SLOTS]>>,
    pub budget: Arc<Mutex<usize>>,
}
impl Drop for ProfilePages {
    fn drop(&mut self) {
        let count = self.pages.len();
        self.pages.clear();
        let mut used = self.budget.lock().expect("采样页预算损坏");
        *used = used.checked_sub(count).expect("重复归还采样页");
    }
}
const _: () = {
    assert!(core::mem::size_of::<ProfileSlot>() == 32);
    assert!(PROFILE_ROOTS.is_multiple_of(8));
    assert!(PROFILE_ROOTS as usize + PROFILE_PAGE_LIMIT * 8 <= 4096);
    assert!(PROFILE_VALUES < 4096);
};
