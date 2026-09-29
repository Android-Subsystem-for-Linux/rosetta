//! 设备基准：直接调用的返回地址与 Gum 静态回填路径。

use core::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

use a64shim::cbinding::gum;

const ITERATIONS: u64 = 5_000_000;
const CODE_G: u64 = 0x10000;

struct State {
    target: u64,
    mapped: bool,
    logical_start: u64,
    transforms: AtomicU64,
    start: Instant,
}

#[unsafe(naked)]
unsafe extern "C" fn guest_loop(_count: u64, _a: u64, _b: u64, _c: u64, _d: u64, _e: u64) {
    core::arch::naked_asm!(
        "1: bl 3f",
        "subs x0, x0, #1",
        "cbnz x0, 1b",
        "svc #0",
        "2: b 2b",
        "3: add x5, x5, #1",
        "ret",
    );
}

unsafe extern "C" fn finish(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<State>() };
    let cpu = unsafe { &*cpu };
    let lr = if state.mapped {
        state.logical_start + CODE_G + 4
    } else {
        state.target + 4
    };
    let valid = cpu.x[0] == 0 && cpu.x[5] == ITERATIONS && cpu.lr == lr;
    let output = format!(
        "DIRECT_CALL_BENCH_{} mapped={} iterations={} elapsed_ns={} lr={:#x} x5={} transforms={}\n",
        if valid { "PASS" } else { "FAIL" },
        state.mapped,
        ITERATIONS,
        state.start.elapsed().as_nanos(),
        cpu.lr,
        cpu.x[5],
        state.transforms.load(Ordering::Acquire),
    );
    unsafe { libc::write(1, output.as_ptr().cast(), output.len()) };
    unsafe { libc::_exit(if valid { 0 } else { 2 }) };
}

unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    _output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<State>() };
    let mut insn: *const gum::cs_insn = ptr::null();
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        let pc = unsafe { (*insn).address };
        if pc == state.target || pc == state.target + 20 {
            state.transforms.fetch_add(1, Ordering::Release);
        }
        if pc == state.target + 12 {
            unsafe { gum::gum_stalker_iterator_put_callout(iterator, Some(finish), data, None) };
            continue;
        }
        unsafe { gum::gum_stalker_iterator_keep(iterator) };
    }
}

pub fn run_direct_call_probe(mapped: bool, logical_start: u64) -> ! {
    assert!(logical_start == 0 || mapped);
    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    let name = b"direct-call-floor\0";
    let fd =
        unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) as i32 };
    assert!(fd >= 0);
    let size = 16usize << 30;
    let floor = unsafe {
        libc::mmap(
            ptr::null_mut(),
            size,
            libc::PROT_NONE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    assert_ne!(floor, libc::MAP_FAILED);
    let target = floor as u64 + CODE_G;
    let page = unsafe {
        libc::mmap(
            target as *mut c_void,
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(page as u64, target);
    unsafe { ptr::copy_nonoverlapping(guest_loop as *const u32, page.cast::<u32>(), 7) };
    assert_eq!(
        unsafe { libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    if mapped {
        let mapping = gum::GumStalkerCodeAddressMapping {
            logical_base: logical_start,
            native_base: floor as u64,
            size: size as u64,
        };
        assert_ne!(
            unsafe { gum::gum_stalker_set_code_address_mapping(stalker, &mapping) },
            0
        );
    }
    let state = Box::into_raw(Box::new(State {
        target,
        mapped,
        logical_start,
        transforms: AtomicU64::new(0),
        start: Instant::now(),
    }));
    let transformer = unsafe {
        gum::gum_stalker_transformer_make_from_callback(Some(transform), state.cast(), None)
    };
    assert!(!transformer.is_null());
    unsafe { gum::gum_stalker_follow_me(stalker, transformer, ptr::null_mut()) };
    let entry: unsafe extern "C" fn(u64, u64, u64, u64, u64, u64) =
        unsafe { core::mem::transmute(target as usize) };
    unsafe { entry(ITERATIONS, 0, 0, 0, 0, 0) };
    panic!("直接调用探针意外返回")
}
