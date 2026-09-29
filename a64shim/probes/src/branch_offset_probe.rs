//! 单线程设备基准：保留 guest 逻辑寄存器的公开 Transformer 间接跳转。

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
    base: u64,
    target: u64,
    logical_start: u64,
    translated: bool,
    gum_mapped: bool,
    target_reg: usize,
    saved_x3: AtomicU64,
    pending: AtomicU64,
    transforms: AtomicU64,
    start: Instant,
}

#[unsafe(naked)]
unsafe extern "C" fn guest_loop(_count: u64, _unused1: u64, _unused2: u64, _target: u64) {
    core::arch::naked_asm!(
        "subs x0, x0, #1",
        "cbz x0, 1f",
        "br x3",
        "1: svc #0",
        "2: b 2b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_loop_x16(_count: u64, _unused1: u64, _unused2: u64, _target: u64) {
    core::arch::naked_asm!(
        "mov x16, x3",
        "subs x0, x0, #1",
        "cbz x0, 1f",
        "br x16",
        "1: svc #0",
        "2: b 2b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_loop_x17(_count: u64, _unused1: u64, _unused2: u64, _target: u64) {
    core::arch::naked_asm!(
        "mov x17, x3",
        "subs x0, x0, #1",
        "cbz x0, 1f",
        "br x17",
        "1: svc #0",
        "2: b 2b",
    );
}

unsafe fn check(ok: i32) {
    assert_ne!(ok, 0);
}

unsafe fn restore_target(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let x3 = gum::arm64_reg_ARM64_REG_X0 + 3;
    let skip = ptr::addr_of!(state.saved_x3).cast::<c_void>();
    unsafe { check(gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17)) };
    unsafe {
        check(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            ptr::addr_of!(state.pending) as u64,
        ))
    };
    unsafe {
        check(gum::gum_arm64_writer_put_ldr_reg_reg_offset(
            writer, x17, x16, 0,
        ))
    };
    unsafe { gum::gum_arm64_writer_put_cbz_reg_label(writer, x17, skip) };
    unsafe {
        check(gum::gum_arm64_writer_put_str_reg_reg_offset(
            writer,
            gum::arm64_reg_ARM64_REG_XZR,
            x16,
            0,
        ))
    };
    unsafe {
        check(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            ptr::addr_of!(state.saved_x3) as u64,
        ))
    };
    unsafe {
        check(gum::gum_arm64_writer_put_ldr_reg_reg_offset(
            writer, x3, x16, 0,
        ))
    };
    unsafe { check(gum::gum_arm64_writer_put_label(writer, skip)) };
    unsafe { check(gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17)) };
}

unsafe fn translate_branch(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let x3 = gum::arm64_reg_ARM64_REG_X0 + 3;
    unsafe { check(gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17)) };
    unsafe {
        check(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            ptr::addr_of!(state.saved_x3) as u64,
        ))
    };
    unsafe {
        check(gum::gum_arm64_writer_put_str_reg_reg_offset(
            writer, x3, x16, 0,
        ))
    };
    unsafe {
        check(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            ptr::addr_of!(state.pending) as u64,
        ))
    };
    unsafe { check(gum::gum_arm64_writer_put_ldr_reg_u64(writer, x17, 1)) };
    unsafe {
        check(gum::gum_arm64_writer_put_str_reg_reg_offset(
            writer, x17, x16, 0,
        ))
    };
    unsafe {
        check(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer, x16, state.base,
        ))
    };
    unsafe {
        check(gum::gum_arm64_writer_put_add_reg_reg_reg(
            writer, x3, x3, x16,
        ))
    };
    unsafe { check(gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17)) };
}

unsafe extern "C" fn finish(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<State>() };
    let cpu = unsafe { &*cpu };
    let expected_x3 = if state.translated || state.gum_mapped {
        state.logical_start + CODE_G
    } else {
        state.target
    };
    let expected_target = if state.gum_mapped {
        state.logical_start + CODE_G
    } else {
        state.target
    };
    let ok = cpu.x[0] == 0
        && cpu.x[3] == expected_x3
        && cpu.x[state.target_reg] == expected_target
        && state.pending.load(Ordering::Acquire) == 0;
    let output = format!(
        "BRANCH_BENCH_{} translated={} gum_mapped={} reg={} iterations={} elapsed_ns={} x3={:#x} target_reg={:#x} transforms={}\n",
        if ok { "PASS" } else { "FAIL" },
        state.translated,
        state.gum_mapped,
        state.target_reg,
        ITERATIONS,
        state.start.elapsed().as_nanos(),
        cpu.x[3],
        cpu.x[state.target_reg],
        state.transforms.load(Ordering::Acquire),
    );
    unsafe { libc::write(1, output.as_ptr().cast(), output.len()) };
    unsafe { libc::_exit(if ok { 0 } else { 2 }) };
}

unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<State>() };
    let writer = unsafe { (*output).writer.arm64 };
    let branch_pc = state.target + if state.target_reg == 3 { 8 } else { 12 };
    let svc_pc = branch_pc + 4;
    let mut insn: *const gum::cs_insn = ptr::null();
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        let pc = unsafe { (*insn).address };
        if pc == state.target || pc == branch_pc {
            state.transforms.fetch_add(1, Ordering::Release);
        }
        if state.translated && pc == state.target {
            unsafe { restore_target(writer, state) };
        }
        if state.translated && pc == branch_pc {
            unsafe { translate_branch(writer, state) };
        }
        if pc == svc_pc {
            unsafe { gum::gum_stalker_iterator_put_callout(iterator, Some(finish), data, None) };
            continue;
        }
        unsafe { gum::gum_stalker_iterator_keep(iterator) };
    }
}

pub fn run_branch_offset_probe(
    translated: bool,
    gum_mapped: bool,
    target_reg: usize,
    logical_start: u64,
) -> ! {
    assert!(!(translated && gum_mapped));
    assert!(logical_start == 0 || gum_mapped);
    assert!(matches!(target_reg, 3 | 16 | 17));
    assert!(target_reg == 3 || !translated);
    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    let name = b"branch-offset-floor\0";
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
    let base = floor as u64;
    let target = base + CODE_G;
    let code = unsafe {
        libc::mmap(
            target as *mut c_void,
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(code as u64, target);
    let (source, count) = match target_reg {
        3 => (guest_loop as *const u32, 5),
        16 => (guest_loop_x16 as *const u32, 6),
        17 => (guest_loop_x17 as *const u32, 6),
        _ => unreachable!(),
    };
    unsafe { ptr::copy_nonoverlapping(source, code.cast::<u32>(), count) };
    assert_eq!(
        unsafe { libc::mprotect(code, 4096, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    if gum_mapped {
        let mapping = gum::GumStalkerCodeAddressMapping {
            logical_base: logical_start,
            native_base: base,
            size: size as u64,
        };
        assert_ne!(
            unsafe { gum::gum_stalker_set_code_address_mapping(stalker, &mapping) },
            0
        );
    }
    let state = Box::into_raw(Box::new(State {
        base,
        target,
        logical_start,
        translated,
        gum_mapped,
        target_reg,
        saved_x3: AtomicU64::new(0),
        pending: AtomicU64::new(0),
        transforms: AtomicU64::new(0),
        start: Instant::now(),
    }));
    let transformer = unsafe {
        gum::gum_stalker_transformer_make_from_callback(Some(transform), state.cast(), None)
    };
    assert!(!transformer.is_null());
    unsafe { gum::gum_stalker_follow_me(stalker, transformer, ptr::null_mut()) };
    let entry: unsafe extern "C" fn(u64, u64, u64, u64) =
        unsafe { core::mem::transmute(target as usize) };
    unsafe {
        entry(
            ITERATIONS,
            0,
            0,
            if translated || gum_mapped {
                logical_start + CODE_G
            } else {
                target
            },
        )
    };
    panic!("guest 间接跳转探针意外返回")
}
