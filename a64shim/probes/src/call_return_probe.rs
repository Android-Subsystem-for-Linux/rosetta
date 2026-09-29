//! 设备基准：guest 逻辑函数指针、逻辑返回地址与 Gum 缓存往返。

use core::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

use a64shim::cbinding::gum;
use crate::ndk_log;

const ITERATIONS: u64 = 5_000_000;
const MAIN_G: u64 = 0x10000;
const CALLEE_G: u64 = 0x20000;

struct State {
    base: u64,
    main: u64,
    callee: u64,
    translated: bool,
    gum_mapped: bool,
    saved_x3: AtomicU64,
    saved_lr: AtomicU64,
    pending: AtomicU64,
    transforms: AtomicU64,
    start: Instant,
}

#[unsafe(naked)]
unsafe extern "C" fn guest_main(_count: u64, _a: u64, _b: u64, _callee: u64, _c: u64, _d: u64) {
    core::arch::naked_asm!(
        "1: blr x3",
        "subs x0, x0, #1",
        "cbnz x0, 1b",
        "svc #0",
        "2: b 2b",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_callee() {
    core::arch::naked_asm!("add x5, x5, #1", "ret");
}

unsafe fn ok(value: i32) {
    assert_ne!(value, 0);
}

unsafe fn before_branch(
    writer: *mut gum::GumArm64Writer,
    state: &State,
    reg: gum::arm64_reg,
    saved: *const AtomicU64,
    tag: u64,
) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    unsafe { ok(gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17)) };
    unsafe {
        ok(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            saved as u64,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_str_reg_reg_offset(
            writer, reg, x16, 0,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            ptr::addr_of!(state.pending) as u64,
        ))
    };
    unsafe { ok(gum::gum_arm64_writer_put_ldr_reg_u64(writer, x17, tag)) };
    unsafe {
        ok(gum::gum_arm64_writer_put_str_reg_reg_offset(
            writer, x17, x16, 0,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer, x16, state.base,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_add_reg_reg_reg(
            writer, reg, reg, x16,
        ))
    };
    unsafe { ok(gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17)) };
}

unsafe fn after_branch(
    writer: *mut gum::GumArm64Writer,
    state: &State,
    reg: gum::arm64_reg,
    saved: *const AtomicU64,
    tag: u64,
    guest_lr: Option<u64>,
) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let skip = saved.cast::<c_void>();
    let restore = ptr::addr_of!(state.transforms).cast::<c_void>();
    unsafe { ok(gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17)) };
    unsafe {
        ok(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            ptr::addr_of!(state.pending) as u64,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_ldr_reg_reg_offset(
            writer, x17, x16, 0,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_sub_reg_reg_imm(
            writer, x17, x17, tag,
        ))
    };
    unsafe { gum::gum_arm64_writer_put_cbz_reg_label(writer, x17, restore) };
    unsafe { gum::gum_arm64_writer_put_b_label(writer, skip) };
    unsafe { ok(gum::gum_arm64_writer_put_label(writer, restore)) };
    unsafe {
        ok(gum::gum_arm64_writer_put_str_reg_reg_offset(
            writer,
            gum::arm64_reg_ARM64_REG_XZR,
            x16,
            0,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_ldr_reg_u64(
            writer,
            x16,
            saved as u64,
        ))
    };
    unsafe {
        ok(gum::gum_arm64_writer_put_ldr_reg_reg_offset(
            writer, reg, x16, 0,
        ))
    };
    if let Some(lr) = guest_lr {
        unsafe {
            ok(gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                gum::arm64_reg_ARM64_REG_LR,
                lr,
            ))
        };
    }
    unsafe { ok(gum::gum_arm64_writer_put_label(writer, skip)) };
    unsafe { ok(gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17)) };
}

unsafe extern "C" fn finish(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<State>() };
    let cpu = unsafe { &*cpu };
    let x3 = if state.translated || state.gum_mapped {
        CALLEE_G
    } else {
        state.callee
    };
    let lr = if state.translated || state.gum_mapped {
        MAIN_G + 4
    } else {
        state.main + 4
    };
    let valid = cpu.x[0] == 0
        && cpu.x[3] == x3
        && cpu.x[5] == ITERATIONS
        && cpu.lr == lr
        && state.pending.load(Ordering::Acquire) == 0;
    let output = format!(
        "CALL_RETURN_BENCH_{} translated={} gum_mapped={} iterations={} elapsed_ns={} x3={:#x} lr={:#x} x5={} transforms={}\n",
        if valid { "PASS" } else { "FAIL" },
        state.translated,
        state.gum_mapped,
        ITERATIONS,
        state.start.elapsed().as_nanos(),
        cpu.x[3],
        cpu.lr,
        cpu.x[5],
        state.transforms.load(Ordering::Acquire),
    );
    unsafe { libc::write(1, output.as_ptr().cast(), output.len()) };
    if let Ok(message) = std::ffi::CString::new(output) {
        unsafe {
            ndk_log::__android_log_write(4, c"RosettaGumNative".as_ptr(), message.as_ptr());
        }
    }
    unsafe { libc::_exit(if valid { 0 } else { 2 }) };
}

unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<State>() };
    let writer = unsafe { (*output).writer.arm64 };
    let mut insn: *const gum::cs_insn = ptr::null();
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        let pc = unsafe { (*insn).address };
        if pc == state.main || pc == state.main + 4 || pc == state.callee {
            state.transforms.fetch_add(1, Ordering::Release);
        }
        if state.translated {
            if pc == state.main {
                unsafe {
                    before_branch(
                        writer,
                        state,
                        gum::arm64_reg_ARM64_REG_X0 + 3,
                        ptr::addr_of!(state.saved_x3),
                        1,
                    )
                };
            } else if pc == state.callee {
                unsafe {
                    after_branch(
                        writer,
                        state,
                        gum::arm64_reg_ARM64_REG_X0 + 3,
                        ptr::addr_of!(state.saved_x3),
                        1,
                        Some(MAIN_G + 4),
                    )
                };
            } else if pc == state.callee + 4 {
                unsafe {
                    before_branch(
                        writer,
                        state,
                        gum::arm64_reg_ARM64_REG_LR,
                        ptr::addr_of!(state.saved_lr),
                        2,
                    )
                };
            } else if pc == state.main + 4 {
                unsafe {
                    after_branch(
                        writer,
                        state,
                        gum::arm64_reg_ARM64_REG_LR,
                        ptr::addr_of!(state.saved_lr),
                        2,
                        None,
                    )
                };
            }
        }
        if pc == state.main + 12 {
            unsafe { gum::gum_stalker_iterator_put_callout(iterator, Some(finish), data, None) };
            continue;
        }
        unsafe { gum::gum_stalker_iterator_keep(iterator) };
    }
}

fn run_at(base: u64, size: usize, translated: bool, gum_mapped: bool) -> ! {
    assert!(!(translated && gum_mapped));
    assert!(base != 0 && size >= CALLEE_G as usize + 4096);
    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    let main = base + MAIN_G;
    let callee = base + CALLEE_G;
    for (at, source, count) in [
        (main, guest_main as *const u32, 5),
        (callee, guest_callee as *const u32, 2),
    ] {
        let page = unsafe {
            libc::mmap(
                at as *mut c_void,
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        assert_eq!(page as u64, at);
        unsafe { ptr::copy_nonoverlapping(source, page.cast::<u32>(), count) };
        assert_eq!(
            unsafe { libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC) },
            0
        );
    }
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    if gum_mapped {
        let mapping = gum::GumStalkerCodeAddressMapping {
            logical_base: 0,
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
        main,
        callee,
        translated,
        gum_mapped,
        saved_x3: AtomicU64::new(0),
        saved_lr: AtomicU64::new(0),
        pending: AtomicU64::new(0),
        transforms: AtomicU64::new(0),
        start: Instant::now(),
    }));
    let transformer = unsafe {
        gum::gum_stalker_transformer_make_from_callback(Some(transform), state.cast(), None)
    };
    assert!(!transformer.is_null());
    unsafe { gum::gum_stalker_follow_me(stalker, transformer, ptr::null_mut()) };
    let entry: unsafe extern "C" fn(u64, u64, u64, u64, u64, u64) =
        unsafe { core::mem::transmute(main as usize) };
    unsafe {
        entry(
            ITERATIONS,
            0,
            0,
            if translated || gum_mapped {
                CALLEE_G
            } else {
                callee
            },
            0,
            0,
        )
    };
    panic!("guest 调用返回探针意外返回")
}

pub fn run_call_return_probe(translated: bool, gum_mapped: bool) -> ! {
    let name = b"call-return-offset-floor\0";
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
    run_at(floor as u64, size, translated, gum_mapped)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runCodeMapNative(
    _env: *mut c_void,
    _class: *mut c_void,
    base: i64,
) {
    assert!(base > 0);
    let worker = std::thread::Builder::new()
        .name("gum-code-map".into())
        .spawn(move || run_at(base as u64, 256usize << 30, false, true))
        .expect("Gum 地址映射探针原生线程启动失败");
    let _ = worker.join();
    panic!("Gum 地址映射探针原生线程意外返回")
}
