mod arch;
mod binding;
mod cbinding;
mod consts;
use std::sync::{Mutex, OnceLock};

uniffi::setup_scaffolding!();

/// uniffi 绑定生成管道的占位导出;阶段 4 换成真正的 worker 控制面。
#[uniffi::export]
pub fn rosetta_ffi_version() -> u32 {
    1
}

/// executor 角色对象(IAddressSpace 的 rust 端)的 uniffi 错误。
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum ShimError {
    #[error("a64shim: {0}")]
    Message(String),
}

/// IAddressSpace.attach 的 rust 端:接收 systrap 四 fd、起 worker 运行时,
/// 返回 guest 窗口容量。入向 fd 所有权随调用移交(映射/dup 完成后本端关闭)。
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[uniffi::export]
pub fn attach(fds: Vec<i32>, native_threads: u32) -> Result<u64, ShimError> {
    if fds.len() != 4 {
        return Err(ShimError::Message(format!(
            "需要 4 个 systrap fd,实收 {}",
            fds.len()
        )));
    }
    if native_threads == 0 || native_threads > 128 {
        return Err(ShimError::Message("nativeThreads 非法(1..=128)".into()));
    }
    eprintln!("a64shim attach: 启动 worker(native_threads={native_threads})");
    let result = unsafe {
        worker::start_from_fds(fds[0], fds[1], fds[2], fds[3], native_threads as usize)
    };
    eprintln!("a64shim attach: start_from_fds => {:?}", result.is_ok());
    for fd in fds {
        unsafe { libc::close(fd) };
    }
    result.map_err(|reason| ShimError::Message(reason.into()))?;
    let (_lo, hi) = guest_memory::bounds()
        .ok_or_else(|| ShimError::Message("worker 客体地址窗未预留".into()))?;
    Ok(hi)
}

/// IAddressSpace.detach 的 rust 端:置 stop 并唤醒执行线程;
/// 进程随后经自终结合同退出。
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[uniffi::export]
pub fn detach() -> Result<(), ShimError> {
    worker::request_stop();
    Ok(())
}
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod context_restore;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod fd_courier;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod guest_memory;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod sys;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod syscall_thread;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod worker;

/// Go 只经本 ABI 装配 Rust 原生执行端；传入的是已完成 FD 会合的映射。
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_worker_start(
    queue: *mut core::ffi::c_void,
    queue_bytes: usize,
    contexts: *mut core::ffi::c_void,
    context_bytes: usize,
    native_threads: usize,
) -> i32 {
    if unsafe { worker::start(queue, queue_bytes, contexts, context_bytes, native_threads) }.is_ok()
    {
        0
    } else {
        -1
    }
}

/// FD 参数保持调用方所有权；shim 在当前 Service PID 内建立共享映射。
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_worker_start_from_fds(
    queue_fd: i32,
    contexts_fd: i32,
    syscall_fd: i32,
    courier_fd: i32,
    native_threads: usize,
) -> i32 {
    if unsafe {
        worker::start_from_fds(
            queue_fd,
            contexts_fd,
            syscall_fd,
            courier_fd,
            native_threads,
        )
    }
    .is_ok()
    {
        0
    } else {
        -1
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub extern "C" fn rosetta_worker_register_code(start: u64, len: u64) -> i32 {
    if worker::register_code(start, len) {
        0
    } else {
        -1
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub extern "C" fn rosetta_worker_invalidate_code(start: u64, len: u64) -> i32 {
    if worker::invalidate_code(start, len) {
        0
    } else {
        -1
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub extern "C" fn rosetta_worker_unregister_code(start: u64, len: u64) -> i32 {
    if worker::unregister_code(start, len) {
        0
    } else {
        -1
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_guest_window(lo: *mut u64, hi: *mut u64) -> i32 {
    if lo.is_null() || hi.is_null() {
        return -1;
    }
    let Some((start, end)) = guest_memory::bounds() else {
        return -1;
    };
    unsafe {
        *lo = start;
        *hi = end
    };
    0
}
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod systrap;

pub use binding::{RosettaSyscallFrame, RosettaSyscallHandler};

#[cfg(feature = "direct-probes")]
pub use binding::entry_public_probe::run_public_entry_probe;

#[cfg(feature = "direct-probes")]
pub use binding::transform_dump_probe::run as run_transform_dump_probe;

#[cfg(feature = "direct-probes")]
pub use binding::transform_dump_probe::run_block as run_transform_dump_block_probe;

#[cfg(feature = "direct-probes")]
pub use binding::transform_dump_probe::run_exec as run_transform_dump_exec_probe;

#[cfg(feature = "direct-probes")]
pub use binding::interrupt_safe_probe::run_interrupt_safe_probe;

#[cfg(feature = "direct-probes")]
pub use binding::interrupt_safe_probe::run_poll_bench;

#[cfg(feature = "direct-probes")]
pub use binding::vector_minimal_probe::run_vector_minimal_probe;

#[cfg(feature = "direct-probes")]
pub use binding::branch_offset_probe::run_branch_offset_probe;

#[cfg(feature = "direct-probes")]
pub use binding::call_return_probe::run_call_return_probe;

#[cfg(feature = "direct-probes")]
pub use binding::invalid_code_probe::run_invalid_code_probe;

#[cfg(feature = "direct-probes")]
pub use binding::direct_call_probe::run_direct_call_probe;

#[cfg(any(feature = "direct-probes", feature = "queue-probes"))]
pub mod probe_abi {
    pub use crate::cbinding::gum::{GumExceptionDetails, GumExceptionHandler};
    pub use crate::cbinding::ndk_signals::ucontext_t;
    pub use crate::cbinding::sysmsg::{
        ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT, MAX_GUEST_CONTEXTS, context_queue,
        context_state_CONTEXT_STATE_FAULT, context_state_CONTEXT_STATE_NONE,
        context_state_CONTEXT_STATE_SYSCALL_TRAP, syscall_sentry_message, syscall_stub_message,
        thread_context,
    };
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_exceptor_add_probe(
    handler: cbinding::gum::GumExceptionHandler,
    user: *mut core::ffi::c_void,
) -> i32 {
    if handler.is_none() {
        return -1;
    }
    let exceptor = unsafe { cbinding::gum::gum_exceptor_obtain() };
    if exceptor.is_null() {
        return -1;
    }
    unsafe { cbinding::gum::gum_exceptor_add(exceptor, handler, user) };
    // 设备探针跟进程同寿命，保留此引用直到退出。
    0
}

/// Opaque C ABI handle for the worker process's single Stalker.
#[repr(C)]
pub struct RosettaStalker {
    _private: u8,
}

struct GlobalStalker {
    stalker: binding::Stalker,
    handler: usize,
    user: usize,
}

static GLOBAL_STALKER: OnceLock<GlobalStalker> = OnceLock::new();
static GLOBAL_STALKER_INIT: Mutex<()> = Mutex::new(());

#[unsafe(no_mangle)]
pub extern "C" fn rosetta_stalker_init(
    handler: RosettaSyscallHandler,
    user: *mut core::ffi::c_void,
) -> *mut RosettaStalker {
    let Some(callback) = handler else {
        return core::ptr::null_mut();
    };
    let Ok(_guard) = GLOBAL_STALKER_INIT.lock() else {
        return core::ptr::null_mut();
    };
    if let Some(global) = GLOBAL_STALKER.get() {
        if global.handler != callback as usize || global.user != user as usize {
            return core::ptr::null_mut();
        }
        return (&global.stalker as *const binding::Stalker)
            .cast_mut()
            .cast();
    }
    let Some(stalker) = binding::Stalker::new(Some(callback), user) else {
        return core::ptr::null_mut();
    };
    if GLOBAL_STALKER
        .set(GlobalStalker {
            stalker,
            handler: callback as usize,
            user: user as usize,
        })
        .is_err()
    {
        return core::ptr::null_mut();
    }
    (&GLOBAL_STALKER.get().expect("singleton published").stalker as *const binding::Stalker)
        .cast_mut()
        .cast()
}

#[cfg(feature = "device-probes")]
#[unsafe(no_mangle)]
pub extern "C" fn rosetta_stalker_new_probe(
    handler: RosettaSyscallHandler,
    user: *mut core::ffi::c_void,
) -> *mut RosettaStalker {
    let Some(inner) = binding::Stalker::new(handler, user) else {
        return core::ptr::null_mut();
    };
    Box::into_raw(Box::new(inner)).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_follow_current(stalker: *mut RosettaStalker) -> i32 {
    // SAFETY: A null handle is rejected; callers own all other pointers.
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.follow_current() { 0 } else { -1 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_register_code(
    stalker: *mut RosettaStalker,
    start: u64,
    len: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.register_code(start, len) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_unregister_code(
    stalker: *mut RosettaStalker,
    start: u64,
    len: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.unregister_code(start, len) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_invalidate_code(
    stalker: *mut RosettaStalker,
    start: u64,
    len: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.invalidate_code(start, len) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_guest_domain(
    stalker: *mut RosettaStalker,
    lo: u64,
    hi: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.set_guest_domain(lo, hi) {
        0
    } else {
        -1
    }
}

#[cfg(feature = "device-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_exit_target(
    stalker: *mut RosettaStalker,
    target: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.set_exit_target(target) {
        0
    } else {
        -1
    }
}

#[cfg(feature = "device-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_exit_stack(
    stalker: *mut RosettaStalker,
    stack_top: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.set_exit_stack(stack_top) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_unfollow_current(stalker: *mut RosettaStalker) {
    // SAFETY: A null handle is a no-op; callers own all other pointers.
    if let Some(stalker) = unsafe { stalker.cast::<binding::Stalker>().as_ref() } {
        stalker.unfollow_current();
    }
}

#[cfg(any(feature = "device-probes", feature = "direct-probes"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_deactivate_current(stalker: *mut RosettaStalker) {
    if let Some(stalker) = unsafe { stalker.cast::<binding::Stalker>().as_ref() } {
        stalker.deactivate_current();
    }
}

#[cfg(any(feature = "device-probes", feature = "direct-probes"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_activate_current(
    stalker: *mut RosettaStalker,
    target: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if target & 3 != 0 {
        return -1;
    }
    stalker.activate_current(target);
    0
}

#[cfg(feature = "device-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_prepare_resume(
    stalker: *mut RosettaStalker,
    target: u64,
    x17: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.prepare_resume(target, x17) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_guest_tls(
    stalker: *mut RosettaStalker,
    value: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    stalker.set_guest_tls(value);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_get_guest_tls(
    stalker: *mut RosettaStalker,
    out: *mut u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return -1;
    };
    *out = stalker.guest_tls();
    0
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_transform_count_probe(
    stalker: *mut RosettaStalker,
) -> u64 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return 0;
    };
    stalker.guest_transform_count()
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_arm_interrupt_probe(
    stalker: *mut RosettaStalker,
    start: u64,
    len: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.arm_interrupt_probe(start, len) {
        0
    } else {
        -1
    }
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_prefetch_probe(
    stalker: *mut RosettaStalker,
    source: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.prefetch_probe(source) {
        0
    } else {
        -1
    }
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_body_probe(
    stalker: *mut RosettaStalker,
    source: u64,
) -> u64 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return 0;
    };
    stalker.body_probe(source)
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_body_for_thread_probe(
    stalker: *mut RosettaStalker,
    tid: u64,
    source: u64,
) -> u64 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return 0;
    };
    stalker.body_for_thread_probe(tid, source)
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_recompile_probe(
    stalker: *mut RosettaStalker,
    source: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.recompile_probe(source) {
        0
    } else {
        -1
    }
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_prepare_entry_probe(
    stalker: *mut RosettaStalker,
    source: u64,
) -> u64 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return 0;
    };
    stalker.prepare_entry(source).unwrap_or(0)
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_dispatch_probe(
    stalker: *mut RosettaStalker,
    target: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.configure_dispatch(target) {
        0
    } else {
        -1
    }
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_native_stack_probe(
    stalker: *mut RosettaStalker,
    top: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.set_native_stack(top) { 0 } else { -1 }
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_request_switch_probe(stalker: *mut RosettaStalker) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.request_switch() { 0 } else { -1 }
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_clear_switch_probe(stalker: *mut RosettaStalker) {
    if let Some(stalker) = unsafe { stalker.cast::<binding::Stalker>().as_ref() } {
        stalker.clear_switch();
    }
}

#[cfg(feature = "direct-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_clear_cache_probe(start: u64, len: u64) {
    unsafe { cbinding::gum::gum_clear_cache(start as *mut core::ffi::c_void, len) };
}

#[cfg(feature = "device-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_free_probe(stalker: *mut RosettaStalker) {
    if !stalker.is_null() {
        drop(unsafe { Box::from_raw(stalker.cast::<binding::Stalker>()) });
    }
}
