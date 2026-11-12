//! Box64 bridge 的公开直接调用缓存。对 Box64 ARM64 dynarec 的 `isSimpleWrapper`
//! 取 1 的 wrapper，dynarec 在 bridge 处直接调用目标函数（`call_n`）；这里在 INT3
//! 慢路径首次遇到 bridge 时把“INT3 地址 → A64 目标、bridge 的 RET”登记给 shim。
//! shim 只认登记的条目，不解析 bridge 的私有布局。

use crate::ffi;
use crate::ffi::box64::{self, onebridge_s, wrapper_t, x64emu_s};
use core::{
    cell::UnsafeCell,
    ffi::c_char,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};
use shim_abi::{
    EXECUTION_BRIDGE_PROBES, EXECUTION_BRIDGE_SLOTS, ExecutionBridge, ExecutionBridgeCache,
};
use std::sync::OnceLock;

const EMPTY_SLOT: ExecutionBridge = ExecutionBridge {
    pc: 0,
    target: 0,
    continuation: 0,
};

/// 供 shim 与本模块共享的静态缓存；写入只经原子字段，Rust 侧不创建引用。
#[repr(transparent)]
struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: 所有跨线程访问都通过槽位的原子字段；没有 Rust 引用跨越调用方。
unsafe impl<T> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    fn get(&self) -> *mut T {
        self.0.get()
    }
}

static BRIDGE_CACHE: SyncCell<ExecutionBridgeCache> = SyncCell::new(ExecutionBridgeCache {
    slots: [EMPTY_SLOT; EXECUTION_BRIDGE_SLOTS],
});

static SORTED_WRAPPERS: OnceLock<Box<[wrapper_t]>> = OnceLock::new();

pub fn cache_address() -> usize {
    BRIDGE_CACHE.get() as usize
}

unsafe fn simple_wrapper(wrapper: wrapper_t) -> bool {
    let sorted = SORTED_WRAPPERS.get_or_init(|| {
        let mut wrappers = box64::SIMPLE_WRAPPERS.to_vec();
        wrappers.sort_unstable_by_key(|wrapper| wrapper_address(*wrapper));
        wrappers.into_boxed_slice()
    });
    sorted
        .binary_search_by_key(&wrapper_address(wrapper), |candidate| {
            wrapper_address(*candidate)
        })
        .is_ok()
}

fn wrapper_address(wrapper: wrapper_t) -> usize {
    wrapper.map(|function| function as usize).unwrap_or(0)
}

/// `R_RIP` 已越过 INT3。与 Box64 dynarec 选择 `call_n` 的条件相同，调用日志打开时
/// 不登记，保留 x64Int3 的追踪。
///
/// # Safety
///
/// `emu` 必须指向有效的 x64emu_t，调用期间保持有效。
pub unsafe fn note_bridge(emu: *mut x64emu_s) {
    // SAFETY: `emu` 有效；bridge 候选地址来自 guest RIP，按 Box64 的签名检查后才读取。
    unsafe {
        let pc = ffi::rip(emu) - 1;
        // onebridge_t 按自身大小对齐，因而字段不跨页；未对齐的是普通 INT3。
        if pc & (core::mem::size_of::<onebridge_s>() as u64 - 1) != 0 {
            return;
        }
        let bridge = pc as *const onebridge_s;
        let field = &(*bridge).__bindgen_anon_1;
        let wrapper: wrapper_t = field.w;
        if ffi::box64::IsBridgeSignature(field.S as c_char, field.C as c_char) == 0
            || field.C3 != 0xc3
            || wrapper.is_none()
            || ffi::env_log() >= ffi::box64::LOG_DEBUG as libc::c_int
            || ffi::env_rolling_log() != 0
            || !simple_wrapper(wrapper)
        {
            return;
        }
        let cache = BRIDGE_CACHE.get();
        let mut index = ((pc >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1)) as usize;
        for _ in 0..EXECUTION_BRIDGE_PROBES {
            let slot = ptr::addr_of_mut!((*cache).slots[index]);
            let published = AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).pc));
            let key = published.load(Ordering::Acquire);
            if key == pc {
                return;
            }
            // 先以不可能的 pc 占槽，再写目标并以 release 发布。
            if key == 0
                && published
                    .compare_exchange(0, u64::MAX, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                (*slot).target = field.f as u64;
                (*slot).continuation = ptr::addr_of!(field.C3) as u64;
                published.store(pc, Ordering::Release);
                return;
            }
            index = (index + 1) & (EXECUTION_BRIDGE_SLOTS - 1);
        }
    }
}

/// 卸载库时其 bridge 地址可能被复用；清空后不会命中旧目标。
///
/// # Safety
///
/// `bridge` 必须来自 Box64 的 bridge 表；调用方保证不再使用待释放的函数。
pub unsafe fn free_bridge(bridge: *mut *mut ffi::bridge::bridge_t) {
    // SAFETY: 缓存是本模块的静态存储；随后调用 Box64 原来的 FreeBridge。
    unsafe {
        let cache = BRIDGE_CACHE.get();
        for index in 0..EXECUTION_BRIDGE_SLOTS {
            let slot = ptr::addr_of_mut!((*cache).slots[index]);
            AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).pc)).store(0, Ordering::Release);
        }
        ffi::bridge::xta64_free_bridge(bridge);
    }
}
