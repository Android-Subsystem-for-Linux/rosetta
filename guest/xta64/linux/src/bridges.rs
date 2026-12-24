//! Box64 bridge 的公开直接调用缓存。对 Box64 ARM64 dynarec 的 `isSimpleWrapper`
//! 取 1 的 wrapper，dynarec 在 bridge 处直接调用目标函数（`call_n`）；这里在 INT3
//! 慢路径首次遇到 bridge 时把“INT3 地址 → A64 目标、bridge 的 RET”登记给 shim。
//! shim 只认登记的条目，不解析 bridge 的私有布局。

use crate::ffi;
use crate::ffi::box64::{self, onebridge_s, wrapper_t, x64emu_s};
use asl_abi_shim::{
    EXECUTION_BRIDGE_CACHE_ALIGN, EXECUTION_BRIDGE_PROBES, EXECUTION_BRIDGE_SLOTS, ExecutionBridge,
    ExecutionBridgeCache,
};
use core::{
    cell::UnsafeCell,
    ffi::c_char,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};
use std::sync::OnceLock;

const EMPTY_SLOT: ExecutionBridge = ExecutionBridge {
    pc: 0,
    seq: 0,
    target: 0,
    continuation: 0,
};

/// 供 shim 与本模块共享的静态缓存；按 16 KB 页对齐独占所在页，避免与其他静态数据共页
/// 导致 shim 写保护折叠触发伪写故障。写入只经原子字段，Rust 侧不创建引用。
#[repr(C, align(16384))]
struct SyncCell<T>(UnsafeCell<T>);

const _: () = {
    assert!(
        core::mem::align_of::<SyncCell<ExecutionBridgeCache>>() == EXECUTION_BRIDGE_CACHE_ALIGN
    );
    assert!(
        core::mem::size_of::<SyncCell<ExecutionBridgeCache>>()
            .is_multiple_of(EXECUTION_BRIDGE_CACHE_ALIGN)
    );
};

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
    wrapper.map_or(0, |function| function as usize)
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
        let Some(pc) = ffi::rip(emu).checked_sub(1) else {
            return;
        };
        // 0 与 u64::MAX 是槽位空/占位哨兵，且 0 不可解引用；
        // onebridge_t 按自身大小对齐，因而字段不跨页；未对齐的是普通 INT3。
        if pc == 0 || pc == u64::MAX || pc & (core::mem::size_of::<onebridge_s>() as u64 - 1) != 0 {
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
        let target = field.f as u64;
        let continuation = ptr::addr_of!(field.C3) as u64;
        let cache = BRIDGE_CACHE.get();
        let mut index = ((pc >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1)) as usize;
        for _ in 0..EXECUTION_BRIDGE_PROBES {
            let slot = ptr::addr_of_mut!((*cache).slots[index]);
            let published = AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).pc));
            let key = published.load(Ordering::Acquire);
            if key == pc {
                return;
            }
            // 先以不可能的 pc 占槽并置奇数序锁，原子写目标/续点后置偶数序锁再发布 pc。
            if key == 0
                && published
                    .compare_exchange(0, u64::MAX, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                let seq = AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).seq));
                let version = seq.load(Ordering::Relaxed);
                seq.store(version.wrapping_add(1), Ordering::Relaxed);
                core::sync::atomic::fence(Ordering::Release);
                AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).target))
                    .store(target, Ordering::Relaxed);
                AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).continuation))
                    .store(continuation, Ordering::Relaxed);
                seq.store(version.wrapping_add(2), Ordering::Release);
                published.store(pc, Ordering::Release);
                return;
            }
            index = (index + 1) & (EXECUTION_BRIDGE_SLOTS - 1);
        }
    }
}

unsafe fn pc_in_bridge(bridge: *const ffi::bridge::bridge_t, pc: u64) -> bool {
    // SAFETY: `bridge` 指向待释放的有效 `bridge_t`，其 `brick_t` 链表在
    // `xta64_free_bridge` 调用前保持不变。
    unsafe {
        let one_size = core::mem::size_of::<onebridge_s>() as u64;
        let mut brick = (*bridge).head;
        while !brick.is_null() {
            let start = (*brick).b as u64;
            let count = (*brick).sz;
            if start != 0 && count > 0 {
                let len = (count as u64).saturating_mul(one_size);
                let end = start.saturating_add(len);
                if (start..end).contains(&pc) {
                    return true;
                }
            }
            brick = (*brick).next;
        }
        false
    }
}

/// 卸载库时其 bridge 地址可能被复用；按待释放 `bridge_t` 的地址范围无锁清槽，
/// 遇到并发写入占位（`u64::MAX`）时自旋等待发布完成后再校验并 `CAS(old_pc, 0)`，
/// 保证 `xta64_free_bridge` 前无活跃写入踩槽且不误清其他库的槽位。
///
/// # Safety
///
/// `bridge` 必须来自 Box64 的 bridge 表；调用方保证不再使用待释放的函数。
pub unsafe fn free_bridge(bridge: *mut *mut ffi::bridge::bridge_t) {
    // SAFETY: 缓存是本模块的静态存储；随后调用 Box64 原来的 FreeBridge。
    unsafe {
        if !bridge.is_null() && !(*bridge).is_null() {
            let bridge_ptr = *bridge;
            let cache = BRIDGE_CACHE.get();
            for index in 0..EXECUTION_BRIDGE_SLOTS {
                let slot = ptr::addr_of_mut!((*cache).slots[index]);
                let published = AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).pc));
                loop {
                    let key = published.load(Ordering::Acquire);
                    if key == 0 {
                        break;
                    }
                    if key == u64::MAX {
                        core::hint::spin_loop();
                        continue;
                    }
                    if !pc_in_bridge(bridge_ptr, key) {
                        break;
                    }
                    if published
                        .compare_exchange(key, u64::MAX, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        let seq = AtomicU64::from_ptr(ptr::addr_of_mut!((*slot).seq));
                        let version = seq.load(Ordering::Relaxed);
                        seq.store(version.wrapping_add(2), Ordering::Release);
                        published.store(0, Ordering::Release);
                        break;
                    }
                }
            }
        }
        ffi::bridge::xta64_free_bridge(bridge);
    }
}
