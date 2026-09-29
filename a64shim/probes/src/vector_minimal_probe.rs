//! 独立诊断：原版 Gum、只 keep 的变换器、常规函数调用，无客体入口或地址重写。

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use a64shim::cbinding::gum;

static CALLOUT_COUNT: AtomicU32 = AtomicU32::new(0);
static CALLOUT_BAD_MASK: AtomicU32 = AtomicU32::new(0);
static CLOBBER_IN_TRANSFORM: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn inspect(cpu: *mut gum::GumCpuContext, _data: *mut core::ffi::c_void) {
    let cpu = unsafe { &*cpu };
    let mut bad = 0;
    for (register, expected) in [(0usize, 0x10u8), (16, 0x16), (17, 0x17), (18, 0x18)] {
        if unsafe { cpu.v[register].q }[0] != expected {
            bad |= 1 << register;
        }
    }
    CALLOUT_BAD_MASK.fetch_or(bad, Ordering::AcqRel);
    CALLOUT_COUNT.fetch_add(1, Ordering::Release);
}

unsafe extern "C" fn keep_only(
    iterator: *mut gum::GumStalkerIterator,
    _output: *mut gum::GumStalkerOutput,
    _data: *mut core::ffi::c_void,
) {
    let mut insn: *const gum::cs_insn = core::ptr::null();
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        if unsafe { (*insn).address } == vector_across_branch as *const () as u64 + 28 {
            if CLOBBER_IN_TRANSFORM.load(Ordering::Acquire) {
                unsafe {
                    core::arch::asm!(
                        "movi v16.16b, #0xa6",
                        "movi v17.16b, #0xa7",
                        "movi v18.16b, #0xa8",
                        out("v16") _, out("v17") _, out("v18") _,
                    );
                }
            }
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(inspect),
                    core::ptr::null_mut(),
                    None,
                )
            };
        }
        unsafe { gum::gum_stalker_iterator_keep(iterator) };
    }
}

#[unsafe(naked)]
unsafe extern "C" fn vector_across_branch() -> u32 {
    core::arch::naked_asm!(
        "movi v0.16b, #0x10",
        "movi v16.16b, #0x16",
        "movi v17.16b, #0x17",
        "movi v18.16b, #0x18",
        "mov w3, #100",
        "b 2f",
        "nop",
        "2: sub w3, w3, #1",
        "cbnz w3, 2b",
        "umov w1, v0.b[0]",
        "cmp w1, #0x10",
        "cset w0, ne",
        "umov w1, v16.b[0]",
        "cmp w1, #0x16",
        "cset w1, ne",
        "orr w0, w0, w1, lsl #1",
        "umov w1, v17.b[0]",
        "cmp w1, #0x17",
        "cset w1, ne",
        "orr w0, w0, w1, lsl #2",
        "umov w1, v18.b[0]",
        "cmp w1, #0x18",
        "cset w1, ne",
        "orr w0, w0, w1, lsl #3",
        "ret",
    );
}

pub fn run_vector_minimal_probe() {
    let clobber = std::env::args().any(|arg| arg == "--clobber-in-transform");
    CLOBBER_IN_TRANSFORM.store(clobber, Ordering::Release);
    let native = unsafe { vector_across_branch() };
    assert_eq!(native, 0, "原生执行的测试代码必须先通过");

    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    unsafe { gum::gum_stalker_set_trust_threshold(stalker, 0) };
    let transformer = unsafe {
        gum::gum_stalker_transformer_make_from_callback(
            Some(keep_only),
            core::ptr::null_mut(),
            None,
        )
    };
    assert!(!transformer.is_null());

    unsafe { gum::gum_stalker_follow_me(stalker, transformer, core::ptr::null_mut()) };
    let followed = unsafe { vector_across_branch() };
    unsafe { gum::gum_stalker_unfollow_me(stalker) };

    println!(
        "VECTOR_MINIMAL clobber={clobber} native_mask={native:#x} gum_mask={followed:#x} callouts={} callout_bad={:#x}",
        CALLOUT_COUNT.load(Ordering::Acquire),
        CALLOUT_BAD_MASK.load(Ordering::Acquire),
    );
    assert_eq!(CALLOUT_COUNT.load(Ordering::Acquire), 100);
    assert_eq!(
        followed, 0,
        "Gum 跳转目标编译路径改写了普通分支前的向量寄存器"
    );
}
