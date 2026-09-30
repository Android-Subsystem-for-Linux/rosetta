//! Gum 的类型和函数来自 bindgen；本层只处理所有权与回调时序。

use core::{ffi::c_void, ptr::NonNull};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crate::cbinding::gum;

/// 本模块(liba64shim)的可执行映射区间,dl_iterate_phdr 实测取 PT_LOAD
/// 最小地址到最大端点。失败返回 None——排除不了时系统照旧可用,但失去
/// 对 Gum 内部再入递归的防护(见 Stalker::new 的注释)。
fn own_module_range() -> Option<gum::GumMemoryRange> {
    use std::sync::atomic::AtomicU64;

    static LO: AtomicU64 = AtomicU64::new(0);
    static HI: AtomicU64 = AtomicU64::new(0);
    extern "C" fn on_phdr(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        _data: *mut c_void,
    ) -> libc::c_int {
        let info = unsafe { &*info };
        if info.dlpi_addr == 0 {
            return 0; // 主映像跳过;本 so 必有非零基址
        }
        #[allow(function_casts_as_integer)]
        let marker = own_module_range as usize as u64;
        let base = info.dlpi_addr as u64;
        // 先判定该模块是否包含本函数(任一 PT_LOAD 覆盖 marker),
        // 是则取该模块全部 PT_LOAD 的总跨度。
        let mut mine = false;
        for i in 0..info.dlpi_phnum {
            let ph = unsafe { &*info.dlpi_phdr.add(i as usize) };
            if ph.p_type == libc::PT_LOAD {
                let lo = base + ph.p_vaddr as u64;
                let hi = lo + ph.p_memsz as u64;
                if lo <= marker && marker < hi {
                    mine = true;
                    break;
                }
            }
        }
        if !mine {
            return 0;
        }
        let mut lo_min = u64::MAX;
        let mut hi_max = 0u64;
        for i in 0..info.dlpi_phnum {
            let ph = unsafe { &*info.dlpi_phdr.add(i as usize) };
            if ph.p_type == libc::PT_LOAD {
                let lo = base + ph.p_vaddr as u64;
                let hi = lo + ph.p_memsz as u64;
                lo_min = lo_min.min(lo);
                hi_max = hi_max.max(hi);
            }
        }
        LO.store(lo_min, Ordering::Relaxed);
        HI.store(hi_max, Ordering::Relaxed);
        1
    }
    unsafe { libc::dl_iterate_phdr(Some(on_phdr), core::ptr::null_mut()) };
    let lo = LO.load(Ordering::Relaxed);
    let hi = HI.load(Ordering::Relaxed);
    if lo == 0 || hi <= lo {
        return None;
    }
    Some(gum::GumMemoryRange {
        base_address: lo,
        size: hi - lo,
    })
}

mod exclusive;
pub(crate) mod fault_sites;
pub mod memory;
mod stalker;
mod xlate;

// 非探针构建下 binding 模块私有,该重导出仅对 probe 构建可见。
#[cfg_attr(not(feature = "probe"), allow(unused_imports))]
pub use stalker::entry::emit_full_entry;

thread_local! {
    // Rust's thread-local storage uses the host bionic TLS. Guest TPIDR_EL0
    // is never installed into the real hardware register.
    static GUEST_TLS: Cell<u64> = const { Cell::new(0) };
    static SWITCH_PENDING: Cell<u64> = const { Cell::new(0) };
    static NATIVE_STACK_TOP: Cell<u64> = const { Cell::new(0) };
    static HOST_X18: Cell<u64> = const { Cell::new(0) };
    static ENTRY_SOURCE: Cell<u64> = const { Cell::new(0) };
    static ENTRY_FRAME: Cell<*const EntryFrame> = const { Cell::new(core::ptr::null()) };
    static ENTRY_PENDING: Cell<u64> = const { Cell::new(0) };
    // 探针直写槽位;默认构建经私有 binding 模块保持 crate 内可见性。
    pub static LOGICAL_SP: Cell<u64> = const { Cell::new(0) };
    pub static BAD_GUEST_ADDRESS: Cell<u64> = const { Cell::new(0) };
    static INTERRUPT_FLAG_PTR: Cell<*const u32> = const { Cell::new(core::ptr::null()) };
    #[cfg(feature = "probe")]
    static EXIT_STACK: Cell<u64> = const { Cell::new(0) };
    #[cfg(feature = "probe")]
    static PENDING_RESUME: Cell<ResumePending> = const { Cell::new(ResumePending { pc: 0, x17: 0, active: false }) };
}

pub(crate) fn guest_tls_slot() -> *const u64 {
    GUEST_TLS.with(|slot| slot.as_ptr().cast_const())
}

pub(crate) fn logical_sp_slot() -> *const u64 {
    LOGICAL_SP.with(|slot| slot.as_ptr().cast_const())
}

pub(crate) fn bad_guest_address_slot() -> *const u64 {
    BAD_GUEST_ADDRESS.with(|slot| slot.as_ptr().cast_const())
}

pub(crate) fn set_interrupt_flag_ptr(flag: *const u32) {
    INTERRUPT_FLAG_PTR.with(|slot| slot.set(flag));
}

#[cfg(feature = "probe")]
#[derive(Clone, Copy)]
struct ResumePending {
    pc: u64,
    x17: u64,
    active: bool,
}

/// C ABI 的客体现场。PC 是只读的原始 SVC 地址；续跑改址须由调度器执行。
#[repr(C)]
pub struct RosettaSyscallFrame {
    pub pc: u64,
    pub sp: u64,
    pub nzcv: u64,
    pub x: [u64; 31],
    pub v: [[u8; 16]; 32],
}

/// 只在原生调度线程与目标客体块之间使用；SP 保留为逻辑值。
#[repr(C, align(16))]
pub struct EntryFrame {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub nzcv: u64,
    pub fpsr: u64,
    pub fpcr: u64,
    pub v: [[u8; 16]; 32],
}

struct EntryLabels {
    skip: u8,
    done: u8,
    after: u8,
}

pub type RosettaSyscallHandler =
    Option<unsafe extern "C" fn(*mut RosettaSyscallFrame, *mut c_void)>;

/// 探针可经 `_state` 直访公开的域/映射基址原子槽;其余字段保持 crate 内。
pub struct CallbackState {
    handler: unsafe extern "C" fn(*mut RosettaSyscallFrame, *mut c_void),
    user: *mut c_void,
    code: RwLock<Arc<Vec<CodeRange>>>,
    // Mapping changes wait for in-flight transforms before collecting blocks
    // to invalidate. Transforms use immutable code-range snapshots and allow
    // same-thread re-entry while a writer is pending.
    transform_gate: RwLock<()>,
    update_serial: Mutex<()>,
    compiled: Mutex<BTreeMap<u64, BTreeMap<u64, CompiledBlock>>>,
    entry_labels: Mutex<Vec<Box<EntryLabels>>>,
    safe_point_handler: OnceLock<unsafe extern "C" fn(*mut gum::GumCpuContext, *mut c_void)>,
    #[cfg(feature = "probe")]
    exit_target: AtomicU64,
    pub guest_lo: AtomicU64,
    pub guest_hi: AtomicU64,
    pub code_native_base: AtomicU64,
    pub code_logical_base: AtomicU64,
    pub code_mapping_size: AtomicU64,
    dispatch_target: AtomicU64,
    #[cfg(feature = "probe")]
    guest_transforms: AtomicU64,
    #[cfg(feature = "probe")]
    interrupt_probe: AtomicBool,
}

#[derive(Clone, Copy)]
struct CodeRange {
    start: u64,
    end: u64,
}

#[derive(Clone, Copy)]
struct CompiledBlock {
    end: u64,
    #[cfg(feature = "probe")]
    body: u64,
    valid: bool,
    entry_capable: bool,
}

impl CallbackState {
    #[cfg(feature = "probe")]
    fn record_guest_transform(&self) {
        self.guest_transforms.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(not(feature = "probe"))]
    fn record_guest_transform(&self) {}

    #[cfg(feature = "probe")]
    fn initial_body_pc(output: *mut gum::GumStalkerOutput) -> u64 {
        unsafe { (*(*output).writer.arm64).pc }
    }

    fn is_guest_code(&self, pc: u64) -> bool {
        let ranges = self.code.read().expect("guest code registry poisoned");
        Self::contains(&ranges, pc)
    }

    fn contains(ranges: &[CodeRange], pc: u64) -> bool {
        let i = ranges.partition_point(|r| r.start <= pc);
        i > 0 && pc < ranges[i - 1].end
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
fn current_tid() -> u64 {
    crate::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as u64
}

#[cfg(not(all(target_arch = "aarch64", target_os = "android")))]
fn current_tid() -> u64 {
    0
}

pub struct Stalker {
    gum: NonNull<gum::GumStalker>,
    transformer: NonNull<gum::GumStalkerTransformer>,
    // Gum callouts retain pointers into this allocation until unfollow and GC.
    // 探针构建下 a64shim-probes 直读公开的原子域字段。
    pub _state: Box<CallbackState>,
    started: AtomicBool,
    followed: Mutex<BTreeSet<u64>>,
}

// SAFETY: Gum synchronizes its process-wide Stalker contexts. Rust-owned
// shared state uses atomics and locks; each TLS value and resume request is
// accessed only by its own native thread. The C ABI caller keeps handler data
// valid and safe for concurrent callbacks until every thread has unfollowed.
unsafe impl Send for Stalker {}
unsafe impl Sync for Stalker {}

const _: () = {
    assert!(core::mem::size_of::<EntryFrame>() == 800);
    assert!(core::mem::size_of::<RosettaSyscallFrame>() == 784);
    assert!(core::mem::size_of::<gum::GumCpuContext>() == 784);
    assert!(core::mem::offset_of!(gum::GumCpuContext, x) == 24);
    assert!(core::mem::offset_of!(gum::GumCpuContext, fp) == 256);
    assert!(core::mem::offset_of!(gum::GumCpuContext, lr) == 264);
    assert!(core::mem::offset_of!(gum::GumCpuContext, v) == 272);
};

impl Stalker {
    pub fn configure_safe_point_handler(
        &self,
        handler: unsafe extern "C" fn(*mut gum::GumCpuContext, *mut c_void),
    ) -> bool {
        !self.started.load(Ordering::Acquire) && self._state.safe_point_handler.set(handler).is_ok()
    }

    fn invalidation_from_control_thread(&self) -> bool {
        !self
            .followed
            .lock()
            .expect("followed thread registry poisoned")
            .contains(&current_tid())
    }

    fn invalidation_targets(&self, start: u64, end: u64) -> Vec<(u64, u64)> {
        let mut compiled = self
            ._state
            .compiled
            .lock()
            .expect("guest block registry poisoned");
        let mut targets = Vec::new();
        for (tid, blocks) in compiled.iter_mut() {
            for (pc, block) in blocks.iter_mut() {
                if *pc < end && block.end > start {
                    targets.push((*tid, *pc));
                    block.valid = false;
                }
            }
        }
        targets
    }

    fn invalidate_targets(&self, targets: Vec<(u64, u64)>) {
        #[cfg(feature = "probe")]
        eprintln!("invalidate: targets={}", targets.len());
        for (tid, pc) in targets {
            #[cfg(feature = "probe")]
            eprintln!("invalidate: gum tid={tid} pc={pc:#x}");
            unsafe {
                gum::gum_stalker_invalidate_for_thread(self.gum.as_ptr(), tid, pc as *const c_void)
            };
            #[cfg(feature = "probe")]
            eprintln!("invalidate: gum returned");
        }
    }

    pub fn new(handler: RosettaSyscallHandler, user: *mut c_void) -> Option<Self> {
        let handler = handler?;
        unsafe { gum::gum_init_embedded() };
        if unsafe { gum::gum_stalker_is_supported() } == 0 {
            return None;
        }
        let state = Box::new(CallbackState {
            handler,
            user,
            code: RwLock::new(Arc::new(Vec::new())),
            transform_gate: RwLock::new(()),
            update_serial: Mutex::new(()),
            compiled: Mutex::new(BTreeMap::new()),
            entry_labels: Mutex::new(Vec::new()),
            safe_point_handler: OnceLock::new(),
            #[cfg(feature = "probe")]
            exit_target: AtomicU64::new(0),
            guest_lo: AtomicU64::new(0),
            guest_hi: AtomicU64::new(0),
            code_native_base: AtomicU64::new(0),
            code_logical_base: AtomicU64::new(0),
            code_mapping_size: AtomicU64::new(0),
            dispatch_target: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            guest_transforms: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            interrupt_probe: AtomicBool::new(false),
        });
        let data = (&*state as *const CallbackState)
            .cast_mut()
            .cast::<c_void>();
        let gum = NonNull::new(unsafe { gum::gum_stalker_new() })?;
        /* 把本模块(Gum 运行时+rust 执行端,静态同链一个 so)从 follow
         * 中排除:follow 的线程进入该域时回原生执行。不排除的话,
         * invalidate→recompile 路径上的 Gum 内部调用(write_prolog 助手、
         * 拦截器懒初始化、模块枚举)会再次进入 stalker 记账,形成
         * write_prolog↔enumerate_modules 四帧无限递归——fork 风暴的
         * invalidation 下实测发生,持有者线程栈 FP 链周期循环、ctx 永不
         * 归还(2026-10-01 ptrace 活体取证)。翻译码在独立分配区、客体
         * 入口在 guest 窗口,均不在本域内,不受影响。 */
        if let Some(range) = own_module_range() {
            unsafe { gum::gum_stalker_exclude(gum.as_ptr(), &range) };
        }
        let transformer = NonNull::new(unsafe {
            gum::gum_stalker_transformer_make_from_callback(Some(stalker::transform), data, None)
        });
        let Some(transformer) = transformer else {
            unsafe { gum::_frida_g_object_unref(gum.as_ptr().cast()) };
            return None;
        };
        Some(Self {
            gum,
            transformer,
            _state: state,
            started: AtomicBool::new(false),
            followed: Mutex::new(BTreeSet::new()),
        })
    }

    /// 仅设置原生调度慢路径；所有客体线程开始 follow 前调用。
    pub fn configure_dispatch(&self, target: u64) -> bool {
        if target == 0 || target & 3 != 0 || self.started.load(Ordering::Acquire) {
            return false;
        }
        self._state.dispatch_target.store(target, Ordering::Release);
        true
    }

    /// 当前原生线程的调度栈；只在切换客体上下文时使用。
    pub fn set_native_stack(&self, top: u64) -> bool {
        if top == 0
            || top & 15 != 0
            || self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&current_tid())
        {
            return false;
        }
        #[cfg(all(target_arch = "aarch64", target_os = "android"))]
        let host_x18: u64 = crate::arch::read_x18();
        #[cfg(not(all(target_arch = "aarch64", target_os = "android")))]
        let host_x18 = 0;
        NATIVE_STACK_TOP.with(|slot| slot.set(top));
        HOST_X18.with(|slot| slot.set(host_x18));
        true
    }

    pub fn request_switch(&self) -> bool {
        if self._state.dispatch_target.load(Ordering::Acquire) == 0
            || !self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&current_tid())
        {
            return false;
        }
        SWITCH_PENDING.with(|slot| slot.set(1));
        true
    }

    pub fn clear_switch(&self) {
        SWITCH_PENDING.with(|slot| slot.set(0));
    }

    pub fn follow_current(&self) -> bool {
        let tid = current_tid();
        if tid == 0 {
            return false;
        }
        if self._state.dispatch_target.load(Ordering::Acquire) != 0
            && NATIVE_STACK_TOP.with(Cell::get) == 0
        {
            return false;
        }
        #[cfg(feature = "probe")]
        if EXIT_STACK.with(Cell::get) & 15 != 0 {
            return false;
        }
        let mut followed = self
            .followed
            .lock()
            .expect("followed thread registry poisoned");
        if !followed.insert(tid) {
            return false;
        }
        drop(followed);
        self.started.store(true, Ordering::Release);
        unsafe {
            gum::gum_stalker_follow_me(
                self.gum.as_ptr(),
                self.transformer.as_ptr(),
                core::ptr::null_mut(),
            )
        };
        true
    }

    pub fn unfollow_current(&self) {
        let tid = current_tid();
        let mut followed = self
            .followed
            .lock()
            .expect("followed thread registry poisoned");
        if !followed.remove(&tid) {
            return;
        }
        drop(followed);
        unsafe { gum::gum_stalker_unfollow_me(self.gum.as_ptr()) };
        self._state
            .compiled
            .lock()
            .expect("guest block registry poisoned")
            .remove(&tid);
    }

    pub fn deactivate_current(&self) {
        unsafe { gum::gum_stalker_deactivate(self.gum.as_ptr()) };
    }

    pub fn activate_current(&self, target: u64) {
        unsafe { gum::gum_stalker_activate(self.gum.as_ptr(), target as *const c_void) };
    }

    #[cfg(feature = "probe")]
    pub fn prepare_resume(&self, target: u64, x17: u64) -> bool {
        if target & 3 != 0
            || !self._state.is_guest_code(target)
            || !self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&current_tid())
        {
            return false;
        }
        PENDING_RESUME.with(|pending| {
            pending.set(ResumePending {
                pc: target,
                x17,
                active: true,
            })
        });
        true
    }

    pub fn set_guest_tls(&self, value: u64) {
        GUEST_TLS.with(|slot| slot.set(value));
    }

    pub fn guest_tls(&self) -> u64 {
        GUEST_TLS.with(Cell::get)
    }

    pub fn set_logical_sp(&self, value: u64) -> bool {
        if value == 0 {
            return false;
        }
        LOGICAL_SP.with(|slot| slot.set(value));
        true
    }

    /// 在已跟踪的原生线程上，让公开的普通调用进入目标客体块。
    /// 已编译但缺少入口前缀的块只在当前线程停稳后重编译。
    pub fn prepare_public_entry(&self, source: u64, frame: *const EntryFrame) -> bool {
        let tid = current_tid();
        if source & 3 != 0
            || frame.is_null()
            || !self._state.is_guest_code(source)
            || !self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&tid)
        {
            return false;
        }
        ENTRY_SOURCE.with(|slot| slot.set(source));
        ENTRY_FRAME.with(|slot| slot.set(frame));
        ENTRY_PENDING.with(|slot| slot.set(1));
        let status = self
            ._state
            .compiled
            .lock()
            .expect("guest block registry poisoned")
            .get(&tid)
            .and_then(|blocks| blocks.get(&source))
            .copied();
        self.deactivate_current();
        match status {
            None => unsafe {
                gum::gum_stalker_prefetch(self.gum.as_ptr(), source as *const c_void, 1)
            },
            Some(block) if !block.valid || !block.entry_capable => unsafe {
                gum::gum_stalker_recompile(self.gum.as_ptr(), source as *const c_void)
            },
            Some(_) => {}
        }
        self.activate_current(source);
        let ready = self
            ._state
            .compiled
            .lock()
            .expect("guest block registry poisoned")
            .get(&tid)
            .and_then(|blocks| blocks.get(&source))
            .is_some_and(|block| block.valid && block.entry_capable);
        ready
    }

    #[cfg(feature = "probe")]
    pub fn guest_transform_count(&self) -> u64 {
        self._state.guest_transforms.load(Ordering::Acquire)
    }

    #[cfg(feature = "probe")]
    pub fn prefetch_probe(&self, source: u64) -> bool {
        if !self._state.is_guest_code(source)
            || !self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&current_tid())
        {
            return false;
        }
        unsafe { gum::gum_stalker_prefetch(self.gum.as_ptr(), source as *const c_void, 1) };
        true
    }

    #[cfg(feature = "probe")]
    pub fn body_probe(&self, source: u64) -> u64 {
        self._state
            .compiled
            .lock()
            .expect("guest block registry poisoned")
            .get(&current_tid())
            .and_then(|blocks| blocks.get(&source))
            .filter(|block| block.valid)
            .map(|block| block.body)
            .unwrap_or(0)
    }

    #[cfg(feature = "probe")]
    pub fn body_for_thread_probe(&self, tid: u64, source: u64) -> u64 {
        self._state
            .compiled
            .lock()
            .expect("guest block registry poisoned")
            .get(&tid)
            .and_then(|blocks| blocks.get(&source))
            .filter(|block| block.valid)
            .map(|block| block.body)
            .unwrap_or(0)
    }

    /// 在当前已跟踪线程的原生调度段准备完整现场入口。
    /// 失效过的块先重编译；尚未编译的块只在 Stalker 停用期间预取。
    #[cfg(feature = "probe")]
    pub fn prepare_entry(&self, source: u64) -> Option<u64> {
        let tid = current_tid();
        if source & 3 != 0
            || !self._state.is_guest_code(source)
            || !self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&tid)
        {
            return None;
        }
        let status = self
            ._state
            .compiled
            .lock()
            .expect("guest block registry poisoned")
            .get(&tid)
            .and_then(|blocks| blocks.get(&source))
            .copied();
        self.deactivate_current();
        match status {
            None => unsafe {
                gum::gum_stalker_prefetch(self.gum.as_ptr(), source as *const c_void, 1)
            },
            Some(CompiledBlock { valid: false, .. }) => unsafe {
                gum::gum_stalker_recompile(self.gum.as_ptr(), source as *const c_void)
            },
            Some(_) => {}
        }
        self.activate_current(source);
        self._state
            .compiled
            .lock()
            .expect("guest block registry poisoned")
            .get(&tid)
            .and_then(|blocks| blocks.get(&source))
            .filter(|block| block.valid)
            .map(|block| block.body)
    }

    #[cfg(feature = "probe")]
    pub fn recompile_probe(&self, source: u64) -> bool {
        if !self._state.is_guest_code(source)
            || !self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&current_tid())
        {
            return false;
        }
        unsafe { gum::gum_stalker_recompile(self.gum.as_ptr(), source as *const c_void) };
        true
    }

    pub fn register_code(&self, start: u64, len: u64) -> bool {
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        if len == 0 || start & 3 != 0 || end & 3 != 0 {
            return false;
        }
        let hi = self._state.guest_hi.load(Ordering::Acquire);
        if hi != 0 && (start < self._state.guest_lo.load(Ordering::Acquire) || end > hi) {
            return false;
        }
        let _update_serial = self
            ._state
            .update_serial
            .lock()
            .expect("guest code update lock poisoned");
        let _transform_gate = self
            ._state
            .transform_gate
            .write()
            .expect("guest transform gate poisoned");
        let mut guard = self
            ._state
            .code
            .write()
            .expect("guest code registry poisoned");
        let mut ranges = (**guard).clone();
        ranges.push(CodeRange { start, end });
        ranges.sort_unstable_by_key(|r| r.start);
        let mut merged: Vec<CodeRange> = Vec::with_capacity(ranges.len());
        for range in ranges.drain(..) {
            if let Some(last) = merged.last_mut() {
                if range.start <= last.end {
                    last.end = last.end.max(range.end);
                    continue;
                }
            }
            merged.push(range);
        }
        *guard = Arc::new(merged);
        true
    }

    pub fn unregister_code(&self, start: u64, len: u64) -> bool {
        if !self.invalidation_from_control_thread() {
            return false;
        }
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        if len == 0 || start & 3 != 0 || end & 3 != 0 {
            return false;
        }
        let _update_serial = self
            ._state
            .update_serial
            .lock()
            .expect("guest code update lock poisoned");
        {
            let ranges = self
                ._state
                .code
                .read()
                .expect("guest code registry poisoned");
            if !ranges
                .iter()
                .any(|range| range.start < end && start < range.end)
            {
                return true;
            }
        }
        let transform_gate = self
            ._state
            .transform_gate
            .write()
            .expect("guest transform gate poisoned");
        let mut guard = self
            ._state
            .code
            .write()
            .expect("guest code registry poisoned");
        let mut ranges = (**guard).clone();
        let mut remaining = Vec::with_capacity(ranges.len() + 1);
        for range in ranges.drain(..) {
            if range.end <= start || range.start >= end {
                remaining.push(range);
            } else {
                if range.start < start {
                    remaining.push(CodeRange {
                        start: range.start,
                        end: start,
                    });
                }
                if range.end > end {
                    remaining.push(CodeRange {
                        start: end,
                        end: range.end,
                    });
                }
            }
        }
        *guard = Arc::new(remaining);
        let targets = self.invalidation_targets(start, end);
        drop(guard);
        drop(transform_gate);
        self.invalidate_targets(targets);
        true
    }

    pub fn invalidate_code(&self, start: u64, len: u64) -> bool {
        if !self.invalidation_from_control_thread() {
            return false;
        }
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        if len == 0 || start & 3 != 0 || end & 3 != 0 {
            return false;
        }
        let _update_serial = self
            ._state
            .update_serial
            .lock()
            .expect("guest code update lock poisoned");
        let transform_gate = self
            ._state
            .transform_gate
            .write()
            .expect("guest transform gate poisoned");
        // Exclude an in-flight transform until its block extent is recorded.
        #[cfg(feature = "probe")]
        eprintln!("invalidate: acquire code write");
        let code = self
            ._state
            .code
            .write()
            .expect("guest code registry poisoned");
        #[cfg(feature = "probe")]
        eprintln!("invalidate: got code write");
        let targets = self.invalidation_targets(start, end);
        #[cfg(feature = "probe")]
        eprintln!("invalidate: got target list");
        drop(code);
        drop(transform_gate);
        self.invalidate_targets(targets);
        true
    }

    #[cfg(feature = "probe")]
    pub fn arm_interrupt_probe(&self, start: u64, len: u64) -> bool {
        self._state.interrupt_probe.store(true, Ordering::Release);
        if self.invalidate_code(start, len) {
            true
        } else {
            self._state.interrupt_probe.store(false, Ordering::Release);
            false
        }
    }

    pub fn set_guest_domain(&self, lo: u64, hi: u64) -> bool {
        if lo >= hi || lo & 3 != 0 || hi & 3 != 0 || self.started.load(Ordering::Acquire) {
            return false;
        }
        if !self
            ._state
            .code
            .read()
            .expect("guest code registry poisoned")
            .is_empty()
        {
            return false;
        }
        self._state.guest_lo.store(lo, Ordering::Release);
        self._state.guest_hi.store(hi, Ordering::Release);
        true
    }

    pub fn configure_code_mapping(
        &self,
        logical_base: u64,
        native_base: u64,
        size: u64,
        on_fault: gum::GumStalkerCodeAddressFaultNotify,
        user_data: *mut c_void,
    ) -> bool {
        if self.started.load(Ordering::Acquire) {
            return false;
        }
        let mapping = gum::GumStalkerCodeAddressMapping {
            logical_base,
            native_base,
            size,
        };
        let configured =
            unsafe { gum::gum_stalker_set_code_address_mapping(self.gum.as_ptr(), &mapping) != 0 };
        configured
            && unsafe {
                gum::gum_stalker_set_code_address_fault_observer(
                    self.gum.as_ptr(),
                    on_fault,
                    user_data,
                ) != 0
            }
            && {
                self._state
                    .code_logical_base
                    .store(logical_base, Ordering::Release);
                self._state.code_mapping_size.store(size, Ordering::Release);
                self._state
                    .code_native_base
                    .store(native_base, Ordering::Release);
                true
            }
    }

    pub fn configure_code_validator(
        &self,
        validate: gum::GumStalkerCodeAddressValidate,
        user_data: *mut c_void,
    ) -> bool {
        if self.started.load(Ordering::Acquire) {
            return false;
        }
        unsafe {
            gum::gum_stalker_set_code_address_validator(self.gum.as_ptr(), validate, user_data) != 0
        }
    }

    pub fn is_registered_code(&self, native_pc: u64) -> bool {
        let code = self
            ._state
            .code
            .read()
            .expect("guest code registry poisoned");
        CallbackState::contains(&code, native_pc)
    }

    #[cfg(feature = "probe")]
    pub fn set_exit_target(&self, target: u64) -> bool {
        if target & 3 != 0 || self.started.load(Ordering::Acquire) {
            return false;
        }
        self._state.exit_target.store(target, Ordering::Release);
        true
    }

    #[cfg(feature = "probe")]
    pub fn set_exit_stack(&self, stack_top: u64) -> bool {
        if stack_top & 15 != 0
            || self
                .followed
                .lock()
                .expect("followed thread registry poisoned")
                .contains(&current_tid())
        {
            return false;
        }
        EXIT_STACK.with(|slot| slot.set(stack_top));
        true
    }
}

impl Drop for Stalker {
    fn drop(&mut self) {
        // The owner must first unfollow every guest thread using this session.
        unsafe {
            gum::_frida_g_object_unref(self.transformer.as_ptr().cast());
            gum::_frida_g_object_unref(self.gum.as_ptr().cast());
        }
    }
}
