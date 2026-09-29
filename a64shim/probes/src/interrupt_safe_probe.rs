//! 设备探针：信号只置原子标记，Gum 缓存块的内联安全点接管现场。

use core::{
    cell::Cell,
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicI32, AtomicU64, Ordering},
};
use std::{
    ffi::CString,
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::entry_public_probe::entry_stub;
use a64shim::binding::{EntryFrame, emit_full_entry as emit_full_restore};
use a64shim::cbinding::gum;
use crate::ndk_log;

const INTERRUPT_SIGNAL: i32 = 45;
const CODE_G: u64 = 0x10000;
const BENCH_WARM: u64 = 10_000;
const BENCH_ITERATIONS: u64 = 5_000_000;
static SENT_NS: AtomicU64 = AtomicU64::new(0);
static PAUSED: AtomicU64 = AtomicU64::new(0);
static RESUME: AtomicU64 = AtomicU64::new(0);
static JIT_PHASE: AtomicU64 = AtomicU64::new(0);
static THREAD_B_TID: AtomicI32 = AtomicI32::new(0);

struct ThreadSlot {
    tid: AtomicI32,
    pending: AtomicU64,
    q_pending: AtomicU64,
}

static THREADS: [ThreadSlot; 16] = [const {
    ThreadSlot {
        tid: AtomicI32::new(0),
        pending: AtomicU64::new(0),
        q_pending: AtomicU64::new(0),
    }
}; 16];

thread_local! {
    static VIRTUAL_TPIDR: Cell<u64> = const { Cell::new(0) };
    static OWN_SLOT: Cell<*const ThreadSlot> = const { Cell::new(ptr::null()) };
}

fn register_current() -> i32 {
    let tid = a64shim::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as i32;
    assert!(tid > 0);
    for slot in &THREADS {
        if slot
            .tid
            .compare_exchange(0, tid, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            OWN_SLOT.with(|cell| cell.set(slot));
            return tid;
        }
    }
    panic!("探针原生线程登记表已满");
}

struct State {
    target: u64,
    base: u64,
    frame: *mut EntryFrame,
    host_tp: u64,
    jit_mode: bool,
    direct_loop: bool,
    preserve_q: bool,
    target_tid: i32,
    bench_mode: bool,
    bench_raw: bool,
    bench_native_ns: u128,
    bench_start: Mutex<Option<Instant>>,
    loop_transforms: AtomicU64,
    warm_transforms: AtomicU64,
    bench_calls: AtomicU64,
}

fn monotonic_ns() -> u64 {
    let mut ts: libc::timespec = unsafe { core::mem::zeroed() };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) },
        0
    );
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

unsafe extern "C" fn signal_mark(_signo: i32, _info: *mut libc::siginfo_t, _ctx: *mut c_void) {
    // 只用裸 gettid 与静态原子表；不访问动态 TLS/Gum/Go/ART。
    let tid = a64shim::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as i32;
    for slot in &THREADS {
        if slot.tid.load(Ordering::Acquire) == tid {
            slot.pending.store(1, Ordering::Release);
            return;
        }
    }
}

fn install_signal() {
    let mut previous: libc::sigaction = unsafe { core::mem::zeroed() };
    assert_eq!(
        unsafe { libc::sigaction(INTERRUPT_SIGNAL, ptr::null(), &mut previous) },
        0
    );
    assert_eq!(
        previous.sa_sigaction,
        libc::SIG_DFL,
        "45 号信号已有宿主处理器"
    );
    let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
    action.sa_sigaction = signal_mark as *const () as usize;
    action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    assert_eq!(unsafe { libc::sigemptyset(&mut action.sa_mask) }, 0);
    assert_eq!(
        unsafe { libc::sigaction(INTERRUPT_SIGNAL, &action, ptr::null_mut()) },
        0
    );
}

unsafe extern "C" fn on_bench(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<State>() };
    let cpu = unsafe { &*cpu };
    let call = state.bench_calls.fetch_add(1, Ordering::AcqRel);
    if call == 0 && cpu.x[0] == 0 {
        unsafe { (*state.frame).x[0] = BENCH_ITERATIONS };
        state.warm_transforms.store(
            state.loop_transforms.load(Ordering::Acquire),
            Ordering::Release,
        );
        *state.bench_start.lock().unwrap() = Some(Instant::now());
        return;
    }
    let elapsed = state
        .bench_start
        .lock()
        .unwrap()
        .take()
        .map(|t| t.elapsed().as_nanos())
        .unwrap_or(0);
    let transforms = state.loop_transforms.load(Ordering::Acquire);
    let ok = call == 1
        && cpu.x[0] == 0
        && cpu.pc == state.target + 12
        && transforms == state.warm_transforms.load(Ordering::Acquire);
    let message = format!(
        "POLL_BENCH_{}_{} native_ns={} gum_ns={} ratio_x100={} transforms={}\n",
        if state.bench_raw { "RAW" } else { "SAFE" },
        if ok { "PASS" } else { "FAIL" },
        state.bench_native_ns,
        elapsed,
        if state.bench_native_ns == 0 {
            0
        } else {
            elapsed * 100 / state.bench_native_ns
        },
        transforms,
    );
    let log = CString::new(message.trim_end()).unwrap();
    unsafe {
        ndk_log::__android_log_write(4, c"RosettaGumNative".as_ptr(), log.as_ptr());
        libc::write(1, message.as_ptr().cast(), message.len());
        libc::_exit(if ok { 0 } else { 2 });
    }
}

unsafe extern "C" fn on_safe(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<State>() };
    let frame = unsafe { &*state.frame };
    let cpu = unsafe { &*cpu };
    let tid = a64shim::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as i32;
    let mut ok = tid == state.target_tid
        && cpu.pc == state.target + 12
        && cpu.pc - state.base == CODE_G + 12;
    ok &= cpu.x[0] > frame.x[0] + 1000;
    let phase = JIT_PHASE.load(Ordering::Acquire);
    for i in 1..29 {
        let expected = if i == 9 || i == 11 {
            0xbeef
        } else if i == 10 && state.jit_mode {
            if phase == 0 { 0x11 } else { 0x55 }
        } else {
            frame.x[i]
        };
        ok &= cpu.x[i] == expected;
    }
    ok &= cpu.fp == frame.x[29] && cpu.lr == frame.x[30];
    ok &= cpu.nzcv & 0xf000_0000 == frame.nzcv;
    let mut first_bad_vector = None;
    let mut bad_vector_mask = 0u32;
    for i in 0..32 {
        if unsafe { cpu.v[i].q } != frame.v[i] {
            ok = false;
            first_bad_vector.get_or_insert(i);
            bad_vector_mask |= 1 << i;
        }
    }
    let fpsr: u64;
    let fpcr: u64;
    let host_tp: u64;
    unsafe {
        core::arch::asm!("mrs {v}, fpsr", v = out(reg) fpsr);
        core::arch::asm!("mrs {v}, fpcr", v = out(reg) fpcr);
        core::arch::asm!("mrs {v}, tpidr_el0", v = out(reg) host_tp);
    }
    ok &= fpsr & (1 << 27) != 0 && fpcr & (1 << 22) != 0;
    ok &= host_tp == state.host_tp;
    ok &= VIRTUAL_TPIDR.with(Cell::get) == 0xbeef;
    ok &= OWN_SLOT.with(|slot| unsafe { (*slot.get()).pending.load(Ordering::Acquire) == 0 });
    if state.preserve_q {
        ok &= OWN_SLOT.with(|slot| unsafe { (*slot.get()).q_pending.load(Ordering::Acquire) == 0 });
    }
    let sent = SENT_NS.load(Ordering::Acquire);
    let latency_us = if sent == 0 {
        0
    } else {
        monotonic_ns().saturating_sub(sent) / 1000
    };
    ok &= sent != 0 && latency_us < 2_000_000;
    if state.jit_mode && phase == 0 && ok {
        PAUSED.store(1, Ordering::Release);
        while RESUME.load(Ordering::Acquire) == 0 {
            std::thread::yield_now();
        }
        return;
    }
    if state.jit_mode {
        ok &= phase == 1;
    }
    let message = format!(
        "{}_{} logical_pc={} logical_sp={} x0={} latency_us={} host_tp_unchanged={} first_bad_vector={:?} bad_mask={:#x}\n",
        if state.jit_mode { "JIT" } else { "SAFE_POINT" },
        if ok { "PASS" } else { "FAIL" },
        cpu.pc - state.base,
        frame.sp,
        cpu.x[0],
        latency_us,
        host_tp == state.host_tp,
        first_bad_vector,
        bad_vector_mask,
    );
    let log = CString::new(message.trim_end()).unwrap();
    unsafe {
        ndk_log::__android_log_write(4, c"RosettaGumNative".as_ptr(), log.as_ptr());
        libc::write(1, message.as_ptr().cast(), message.len());
        libc::_exit(if ok { 0 } else { 2 });
    }
}

unsafe fn emit_poll(
    writer: *mut gum::GumArm64Writer,
    state: &State,
    data: *mut c_void,
    iterator: *mut gum::GumStalkerIterator,
) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let skip = ptr::addr_of!(state.target).cast::<c_void>();
    let done = ptr::addr_of!(state.frame).cast::<c_void>();
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    let slot = OWN_SLOT.with(Cell::get);
    assert!(!slot.is_null());
    let pending = unsafe { ptr::addr_of!((*slot).pending) as u64 };
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, pending) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x16, 0) },
        0
    );
    unsafe { gum::gum_arm64_writer_put_cbz_reg_label(writer, x17, skip) };
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_str_reg_reg_offset(
                writer,
                gum::arm64_reg_ARM64_REG_XZR,
                x16,
                0,
            )
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    unsafe { gum::gum_stalker_iterator_put_callout(iterator, Some(on_safe), data, None) };
    unsafe { gum::gum_arm64_writer_put_b_label(writer, done) };
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, skip) }, 0);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, done) }, 0);
}

unsafe fn emit_q_preserve_before_branch(writer: *mut gum::GumArm64Writer) {
    let slot = OWN_SLOT.with(Cell::get);
    assert!(!slot.is_null());
    let q_pending = unsafe { ptr::addr_of!((*slot).q_pending) as u64 };
    let q0 = gum::arm64_reg_ARM64_REG_Q0;
    let sp = gum::arm64_reg_ARM64_REG_SP;
    for i in (8..32u32).step_by(2) {
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_stp_reg_reg_reg_offset(
                    writer,
                    q0 + i,
                    q0 + i + 1,
                    sp,
                    -32,
                    3,
                )
            },
            0
        );
    }
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, q_pending) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x17, 1) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_str_reg_reg_offset(writer, x17, x16, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe fn emit_q_restore_at_target(writer: *mut gum::GumArm64Writer, state: &State) {
    let slot = OWN_SLOT.with(Cell::get);
    assert!(!slot.is_null());
    let q_pending = unsafe { ptr::addr_of!((*slot).q_pending) as u64 };
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let skip = ptr::addr_of!(state.preserve_q).cast::<c_void>();
    let done = ptr::addr_of!(state.jit_mode).cast::<c_void>();
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, q_pending) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x16, 0) },
        0
    );
    unsafe { gum::gum_arm64_writer_put_cbz_reg_label(writer, x17, skip) };
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_str_reg_reg_offset(
                writer,
                gum::arm64_reg_ARM64_REG_XZR,
                x16,
                0,
            )
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    let q0 = gum::arm64_reg_ARM64_REG_Q0;
    let sp = gum::arm64_reg_ARM64_REG_SP;
    for i in (8..32u32).step_by(2).rev() {
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_ldp_reg_reg_reg_offset(
                    writer,
                    q0 + i,
                    q0 + i + 1,
                    sp,
                    32,
                    1,
                )
            },
            0
        );
    }
    unsafe { gum::gum_arm64_writer_put_b_label(writer, done) };
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, skip) }, 0);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, done) }, 0);
}

unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<State>() };
    let writer = unsafe { (*output).writer.arm64 };
    let mut insn: *const gum::cs_insn = ptr::null();
    let mut first = true;
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        let pc = unsafe { (*insn).address };
        if pc == entry_stub as *const () as u64 {
            assert_ne!(
                unsafe {
                    gum::gum_arm64_writer_put_ldr_reg_u64(
                        writer,
                        gum::arm64_reg_ARM64_REG_X17,
                        state.target,
                    )
                },
                0
            );
        }
        if first && pc == state.target {
            unsafe { emit_full_restore(writer, state.frame) };
        }
        if state.bench_mode && first && pc == state.target + 4 {
            state.loop_transforms.fetch_add(1, Ordering::Release);
        }
        first = false;
        if state.bench_mode {
            if pc == state.target + 4 && !state.bench_raw {
                unsafe { emit_poll(writer, state, data, iterator) };
            }
            if pc == state.target + 12 {
                unsafe {
                    gum::gum_stalker_iterator_put_callout(iterator, Some(on_bench), data, None)
                };
                continue;
            }
            unsafe { gum::gum_stalker_iterator_keep(iterator) };
            continue;
        }
        if pc == state.target + 4 {
            let x16 = gum::arm64_reg_ARM64_REG_X16;
            let x17 = gum::arm64_reg_ARM64_REG_X17;
            let x11 = gum::arm64_reg_ARM64_REG_X0 + 11;
            let slot = VIRTUAL_TPIDR.with(|v| v.as_ptr() as u64);
            assert_ne!(
                unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
                0
            );
            assert_ne!(
                unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, slot) },
                0
            );
            assert_ne!(
                unsafe { gum::gum_arm64_writer_put_str_reg_reg_offset(writer, x11, x16, 0) },
                0
            );
            assert_ne!(
                unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
                0
            );
            continue;
        }
        if pc == state.target + 8 {
            let x9 = gum::arm64_reg_ARM64_REG_X0 + 9;
            let slot = VIRTUAL_TPIDR.with(|v| v.as_ptr() as u64);
            assert_ne!(
                unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x9, slot) },
                0
            );
            assert_ne!(
                unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x9, x9, 0) },
                0
            );
            continue;
        }
        if pc == state.target + 12 {
            if state.preserve_q {
                unsafe { emit_q_restore_at_target(writer, state) };
            }
            if state.direct_loop {
                let loop_label = ptr::addr_of!(state.host_tp).cast::<c_void>();
                assert_ne!(
                    unsafe { gum::gum_arm64_writer_put_label(writer, loop_label) },
                    0
                );
            }
            unsafe { emit_poll(writer, state, data, iterator) };
        }
        if state.direct_loop && pc == state.target + 16 {
            let loop_label = ptr::addr_of!(state.host_tp).cast::<c_void>();
            unsafe { gum::gum_arm64_writer_put_b_label(writer, loop_label) };
            continue;
        }
        if state.preserve_q && pc == state.target + 16 {
            unsafe { emit_q_preserve_before_branch(writer) };
        }
        unsafe { gum::gum_stalker_iterator_keep(iterator) };
    }
}

pub fn run_interrupt_safe_probe(
    external_base: Option<u64>,
    jit_mode: bool,
    two_threads: bool,
    force_direct: bool,
    force_preserve: bool,
) -> ! {
    let no_signal = std::env::args().any(|arg| arg == "--no-signal");
    let direct_loop = force_direct || std::env::args().any(|arg| arg == "--direct-loop");
    let preserve_q = force_preserve || std::env::args().any(|arg| arg == "--preserve-q");
    assert!(!jit_mode || !direct_loop);
    assert!(!jit_mode || !preserve_q);
    assert!(!direct_loop || !preserve_q);
    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    let base = if let Some(base) = external_base {
        base
    } else {
        let name = b"gum-interrupt-floor\0";
        let fd = unsafe {
            libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) as i32
        };
        assert!(fd >= 0);
        let floor = unsafe {
            libc::mmap(
                ptr::null_mut(),
                16usize << 30,
                libc::PROT_NONE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        assert_ne!(floor, libc::MAP_FAILED);
        floor as u64
    };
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
    let words: &[u32] = if jit_mode {
        &[
            0xd297_ddeb,
            0xd51b_d04b,
            0xd53b_d049,
            0x9100_0400,
            0xd280_022a,
            0x17ff_fffe,
        ]
    } else {
        &[
            0xd297_ddeb,
            0xd51b_d04b,
            0xd53b_d049,
            0x9100_0400,
            0x17ff_ffff,
        ]
    };
    unsafe { ptr::copy_nonoverlapping(words.as_ptr(), code.cast::<u32>(), words.len()) };
    assert_eq!(
        unsafe { libc::mprotect(code, 4096, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    let mut frame = Box::new(EntryFrame {
        x: [0; 31],
        sp: 0x8000_0100,
        pc: target,
        nzcv: 0x4000_0000,
        fpsr: 1 << 27,
        fpcr: 1 << 22,
        v: [[0; 16]; 32],
    });
    for i in 0..31 {
        frame.x[i] = 0x100 + i as u64;
    }
    for (i, reg) in frame.v.iter_mut().enumerate() {
        for (j, byte) in reg.iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(11).wrapping_add(j as u8);
        }
    }
    let frame = Box::leak(frame) as *mut EntryFrame;
    let host_tp: u64;
    unsafe { core::arch::asm!("mrs {v}, tpidr_el0", v = out(reg) host_tp) };
    VIRTUAL_TPIDR.with(|v| v.set(0));
    let target_tid = register_current();
    let state = Box::into_raw(Box::new(State {
        target,
        base,
        frame,
        host_tp,
        jit_mode,
        direct_loop,
        preserve_q,
        target_tid,
        bench_mode: false,
        bench_raw: false,
        bench_native_ns: 0,
        bench_start: Mutex::new(None),
        loop_transforms: AtomicU64::new(0),
        warm_transforms: AtomicU64::new(0),
        bench_calls: AtomicU64::new(0),
    }));
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    unsafe { gum::gum_stalker_set_trust_threshold(stalker, 0) };
    let transformer = unsafe {
        gum::gum_stalker_transformer_make_from_callback(Some(transform), state.cast(), None)
    };
    assert!(!transformer.is_null());
    let _alt = a64shim::context_restore::AltStack::new().unwrap();
    install_signal();
    let pid = unsafe { libc::getpid() };
    let tid = target_tid;
    if two_threads {
        let stalker_addr = stalker as usize;
        let transformer_addr = transformer as usize;
        std::thread::spawn(move || {
            let _alt = a64shim::context_restore::AltStack::new().unwrap();
            VIRTUAL_TPIDR.with(|v| v.set(0));
            let second = register_current();
            THREAD_B_TID.store(second, Ordering::Release);
            let follow = gum::gum_stalker_follow_me as *const () as u64;
            let stub = entry_stub as *const () as u64;
            unsafe {
                core::arch::asm!(
                    "mov x30, x15", "br x16",
                    in("x0") stalker_addr as u64,
                    in("x1") transformer_addr as u64,
                    in("x2") 0u64,
                    in("x15") stub,
                    in("x16") follow,
                    options(noreturn),
                )
            }
        });
    }
    let stalker_addr = stalker as usize;
    let code_addr = code as usize;
    if jit_mode {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(4));
            unsafe { libc::_exit(6) };
        });
    }
    std::thread::spawn(move || {
        if two_threads {
            let deadline = Instant::now() + Duration::from_secs(2);
            while THREAD_B_TID.load(Ordering::Acquire) == 0 {
                if Instant::now() >= deadline {
                    unsafe { libc::_exit(7) }
                }
                std::thread::yield_now();
            }
        }
        let code = code_addr as *mut c_void;
        std::thread::sleep(Duration::from_millis(50));
        SENT_NS.store(monotonic_ns(), Ordering::Release);
        if no_signal {
            THREADS
                .iter()
                .find(|slot| slot.tid.load(Ordering::Acquire) == tid)
                .expect("目标线程已登记")
                .pending
                .store(1, Ordering::Release);
        } else if unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, INTERRUPT_SIGNAL) } != 0 {
            unsafe { libc::_exit(3) };
        }
        if jit_mode {
            let deadline = Instant::now() + Duration::from_secs(2);
            while PAUSED.load(Ordering::Acquire) == 0 {
                if Instant::now() >= deadline {
                    unsafe { libc::_exit(5) };
                }
                std::thread::yield_now();
            }
            assert_eq!(
                unsafe { libc::mprotect(code, 4096, libc::PROT_READ | libc::PROT_WRITE) },
                0
            );
            unsafe {
                code.cast::<u32>().add(3).write_volatile(0x9100_0800); // add x0,x0,#2
                code.cast::<u32>().add(4).write_volatile(0xd280_0aaa); // mov x10,#0x55
                gum::gum_clear_cache(code, 24);
            }
            assert_eq!(
                unsafe { libc::mprotect(code, 4096, libc::PROT_READ | libc::PROT_EXEC) },
                0
            );
            unsafe {
                gum::gum_stalker_invalidate_for_thread(
                    stalker_addr as *mut gum::GumStalker,
                    tid as u64,
                    (target + 12) as *const c_void,
                );
            }
            JIT_PHASE.store(1, Ordering::Release);
            RESUME.store(1, Ordering::Release);
            std::thread::sleep(Duration::from_millis(20));
            SENT_NS.store(monotonic_ns(), Ordering::Release);
            if unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, INTERRUPT_SIGNAL) } != 0 {
                unsafe { libc::_exit(3) };
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        unsafe { libc::_exit(4) };
    });
    let follow = gum::gum_stalker_follow_me as *const () as u64;
    let stub = entry_stub as *const () as u64;
    unsafe {
        core::arch::asm!(
            "mov x30, x15", "br x16",
            in("x0") stalker as u64, in("x1") transformer as u64,
            in("x2") 0u64, in("x15") stub, in("x16") follow,
            options(noreturn),
        )
    }
}

pub fn run_poll_bench(external_base: Option<u64>, raw: bool) -> ! {
    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    let base = if let Some(base) = external_base {
        base
    } else {
        let name = b"gum-poll-floor\0";
        let fd = unsafe {
            libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) as i32
        };
        assert!(fd >= 0);
        let floor = unsafe {
            libc::mmap(
                ptr::null_mut(),
                16usize << 30,
                libc::PROT_NONE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        assert_ne!(floor, libc::MAP_FAILED);
        floor as u64
    };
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
    let words = [
        0x1400_0001,
        0xf100_0400,
        0x54ff_ffe1,
        0xd400_0001,
        0x17ff_fffc,
    ];
    unsafe { ptr::copy_nonoverlapping(words.as_ptr(), code.cast::<u32>(), words.len()) };
    assert_eq!(
        unsafe { libc::mprotect(code, 4096, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    let native_code = unsafe {
        libc::mmap(
            (target + 4096) as *mut c_void,
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(native_code as u64, target + 4096);
    let native_words = [0x1400_0001, 0xf100_0400, 0x54ff_ffe1, 0xd65f_03c0];
    unsafe {
        ptr::copy_nonoverlapping(
            native_words.as_ptr(),
            native_code.cast::<u32>(),
            native_words.len(),
        )
    };
    assert_eq!(
        unsafe { libc::mprotect(native_code, 4096, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    let native: unsafe extern "C" fn(u64) -> u64 =
        unsafe { core::mem::transmute(native_code.byte_add(4)) };
    let start = Instant::now();
    let result = unsafe { native(BENCH_ITERATIONS) };
    let native_ns = start.elapsed().as_nanos();
    assert_eq!(result, 0);

    let mut frame = Box::new(EntryFrame {
        x: [0; 31],
        sp: 0x8000_0100,
        pc: target,
        nzcv: 0x4000_0000,
        fpsr: 1 << 27,
        fpcr: 1 << 22,
        v: [[0; 16]; 32],
    });
    for i in 0..31 {
        frame.x[i] = 0x100 + i as u64;
    }
    frame.x[0] = BENCH_WARM;
    let frame = Box::leak(frame) as *mut EntryFrame;
    let host_tp: u64;
    unsafe { core::arch::asm!("mrs {v}, tpidr_el0", v = out(reg) host_tp) };
    VIRTUAL_TPIDR.with(|v| v.set(0xbeef));
    let target_tid = register_current();
    let state = Box::into_raw(Box::new(State {
        target,
        base,
        frame,
        host_tp,
        jit_mode: false,
        direct_loop: false,
        preserve_q: false,
        target_tid,
        bench_mode: true,
        bench_raw: raw,
        bench_native_ns: native_ns,
        bench_start: Mutex::new(None),
        loop_transforms: AtomicU64::new(0),
        warm_transforms: AtomicU64::new(0),
        bench_calls: AtomicU64::new(0),
    }));
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    let transformer = unsafe {
        gum::gum_stalker_transformer_make_from_callback(Some(transform), state.cast(), None)
    };
    assert!(!transformer.is_null());
    let follow = gum::gum_stalker_follow_me as *const () as u64;
    let stub = entry_stub as *const () as u64;
    unsafe {
        core::arch::asm!(
            "mov x30, x15", "br x16",
            in("x0") stalker as u64, in("x1") transformer as u64,
            in("x2") 0u64, in("x15") stub, in("x16") follow,
            options(noreturn),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runPollBenchNative(
    _env: *mut c_void,
    _klass: *mut c_void,
    base: i64,
    raw: u8,
) {
    assert!(base > 0 && (base as u64) & 4095 == 0);
    run_poll_bench(Some(base as u64), raw != 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runInterruptNative(
    _env: *mut c_void,
    _klass: *mut c_void,
    base: i64,
    kind: i32,
) {
    assert!(base > 0 && (base as u64) & 4095 == 0);
    assert!((0..=4).contains(&kind));
    run_interrupt_safe_probe(
        Some(base as u64),
        kind == 1,
        kind == 2,
        kind == 3,
        kind == 4,
    )
}
