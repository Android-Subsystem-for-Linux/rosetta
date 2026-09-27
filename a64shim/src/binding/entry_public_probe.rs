//! 仅设备探针：用公开 follow_me 契约进入入口块，在变换器中恢复全帧。
//! 不使用变换缓存体地址；硬件 SP 暂留原生栈，故此探针不证明 SP 平移。

use core::{
    ffi::c_void,
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::{ffi::CString, sync::Mutex, time::Instant};

use crate::cbinding::{gum, ndk_log};

thread_local! {
    static GUEST_TPIDR: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

#[repr(C, align(16))]
pub(super) struct EntryFrame {
    pub(super) x: [u64; 31],
    pub(super) sp: u64,
    pub(super) pc: u64,
    pub(super) nzcv: u64,
    pub(super) fpsr: u64,
    pub(super) fpcr: u64,
    pub(super) v: [[u8; 16]; 32],
}

struct State {
    target: u64,
    frame: *mut EntryFrame,
    base: u64,
    data_g: u64,
    offset_mode: bool,
    fault_mode: bool,
    guard_mode: bool,
    code_faults: AtomicUsize,
    data_faults: AtomicUsize,
    bench_mode: bool,
    bench_raw: bool,
    bench_pair: bool,
    bench_native_ns: u128,
    bench_start: Mutex<Option<Instant>>,
    bench_warm_transforms: AtomicUsize,
    logical_sp: AtomicU64,
    saved_x3: AtomicU64,
    branch_pending: AtomicU64,
    calls: AtomicUsize,
    transforms: AtomicUsize,
}

static ENTRY_PENDING: AtomicU64 = AtomicU64::new(1);
const BENCH_WARM: u64 = 10_000;
const BENCH_ITERATIONS: u64 = 5_000_000;
const OFFSET_CODE: [u32; 14] = [
    0xf940_0020,
    0x9100_0400,
    0xf900_0020,
    0x9100_03e4,
    0xf81f_0fe0,
    0xf940_03e5,
    0x9100_43ff,
    0xc85f_7c27,
    0x9100_04e7,
    0xc808_7c27,
    0x1000_0046,
    0xd61f_0060,
    0xd400_0001,
    0xd420_0000,
];

#[unsafe(naked)]
pub(super) unsafe extern "C" fn entry_stub() -> ! {
    core::arch::naked_asm!("br x17");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_target() -> ! {
    core::arch::naked_asm!("1: svc #0", "b 1b");
}

fn xreg(n: u32) -> gum::arm64_reg {
    match n {
        0..=28 => gum::arm64_reg_ARM64_REG_X0 + n,
        29 => gum::arm64_reg_ARM64_REG_FP,
        30 => gum::arm64_reg_ARM64_REG_LR,
        _ => unreachable!(),
    }
}

pub(super) unsafe fn emit_full_restore(writer: *mut gum::GumArm64Writer, frame: *const EntryFrame) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x9 = xreg(9);
    // Frida 17.17.0 gumarm64writer.h 的公开 GumArm64IndexMode 枚举值。
    let mode: gum::GumArm64IndexMode = 2;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, frame as u64) },
        0
    );
    for (off, msr) in [
        (offset_of!(EntryFrame, nzcv), 0u32),
        (offset_of!(EntryFrame, fpsr), 0xd51b_4429u32),
        (offset_of!(EntryFrame, fpcr), 0xd51b_4409u32),
    ] {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x9, x16, off as u64) },
            0
        );
        if msr == 0 {
            unsafe { gum::gum_arm64_writer_put_mov_nzcv_reg(writer, x9) };
        } else {
            unsafe { gum::gum_arm64_writer_put_instruction(writer, msr) };
        }
    }
    let q0 = gum::arm64_reg_ARM64_REG_Q0;
    for i in 0..16u32 {
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_ldp_reg_reg_reg_offset(
                    writer,
                    q0 + 2 * i,
                    q0 + 2 * i + 1,
                    x16,
                    (offset_of!(EntryFrame, v) + 32 * i as usize) as i64,
                    mode,
                )
            },
            0
        );
    }
    for i in [0u32, 2, 4, 6, 8, 10, 12, 14, 18, 20, 22, 24, 26, 28] {
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_ldp_reg_reg_reg_offset(
                    writer,
                    xreg(i),
                    xreg(i + 1),
                    x16,
                    (8 * i) as i64,
                    mode,
                )
            },
            0
        );
    }
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, xreg(30), x16, 240) },
        0
    );
    // 无 writeback：先读取 x16 基址，再写回 guest x16/x17。
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldp_reg_reg_reg_offset(writer, x16, xreg(17), x16, 128, mode)
        },
        0
    );
}

unsafe fn emit_conditional_restore(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let skip = ptr::addr_of!(state.target).cast::<c_void>();
    let done = ptr::addr_of!(state.frame).cast::<c_void>();
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, ptr::addr_of!(ENTRY_PENDING) as u64)
        },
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
    unsafe { emit_full_restore(writer, state.frame) };
    unsafe { gum::gum_arm64_writer_put_b_label(writer, done) };
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, skip) }, 0);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, done) }, 0);
}

unsafe fn emit_offset_access(writer: *mut gum::GumArm64Writer, base: u64, store: bool) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let x1 = xreg(1);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, base) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_add_reg_reg_reg(writer, x17, x1, x16) },
        0
    );
    if store {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_str_reg_reg_offset(writer, xreg(0), x17, 0) },
            0
        );
    } else {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, xreg(0), x17, 0) },
            0
        );
    }
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe fn emit_bench_pair_load(writer: *mut gum::GumArm64Writer, base: u64) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, base) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_add_reg_reg_reg(writer, x17, xreg(1), x16) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, xreg(0), x17, 0) },
        0
    );
}

unsafe fn emit_bench_pair_store(writer: *mut gum::GumArm64Writer) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_str_reg_reg_offset(writer, xreg(0), x17, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe fn emit_sp_read(writer: *mut gum::GumArm64Writer, state: &State) {
    let x4 = xreg(4);
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                x4,
                ptr::addr_of!(state.logical_sp) as u64,
            )
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x4, x4, 0) },
        0
    );
}

unsafe fn emit_sp_store_preindex(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                x16,
                ptr::addr_of!(state.logical_sp) as u64,
            )
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x16, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_sub_reg_reg_imm(writer, x17, x17, 16) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, state.base) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_add_reg_reg_reg(writer, x17, x17, x16) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_str_reg_reg_offset(writer, xreg(0), x17, 0) },
        0
    );
    // A64 写回在成功访存后才生效；先存入客体，再提交逻辑 SP。
    // 若 str 缺页，fault handler 仍看到指令执行前的逻辑 SP。
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_sub_reg_reg_reg(writer, x17, x17, x16) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                x16,
                ptr::addr_of!(state.logical_sp) as u64,
            )
        },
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

unsafe fn emit_sp_load(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                x16,
                ptr::addr_of!(state.logical_sp) as u64,
            )
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x16, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, state.base) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_add_reg_reg_reg(writer, x17, x17, x16) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, xreg(5), x17, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe fn emit_sp_add(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                x16,
                ptr::addr_of!(state.logical_sp) as u64,
            )
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x16, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_add_reg_reg_imm(writer, x17, x17, 16) },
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

unsafe fn emit_atomic_base(writer: *mut gum::GumArm64Writer, base: u64, restore: bool) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let x1 = xreg(1);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, base) },
        0
    );
    if restore {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_sub_reg_reg_reg(writer, x1, x1, x16) },
            0
        );
    } else {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_add_reg_reg_reg(writer, x1, x1, x16) },
            0
        );
    }
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe fn emit_indirect_branch_prepare(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, ptr::addr_of!(state.saved_x3) as u64)
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_str_reg_reg_offset(writer, xreg(3), x16, 0) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                x16,
                ptr::addr_of!(state.branch_pending) as u64,
            )
        },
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
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, state.base) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_add_reg_reg_reg(writer, xreg(3), xreg(3), x16) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe fn emit_indirect_branch_restore(writer: *mut gum::GumArm64Writer, state: &State) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let skip = ptr::addr_of!(state.saved_x3).cast::<c_void>();
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                x16,
                ptr::addr_of!(state.branch_pending) as u64,
            )
        },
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
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, ptr::addr_of!(state.saved_x3) as u64)
        },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, xreg(3), x16, 0) },
        0
    );
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, skip) }, 0);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe extern "C" fn resolve_probe_fault(
    details: *mut gum::GumExceptionDetails,
    data: *mut c_void,
) -> i32 {
    if details.is_null() || data.is_null() {
        return 0;
    }
    let state = unsafe { &*data.cast::<State>() };
    let addr = unsafe { (*details).memory.address as u64 };
    let code = state.target;
    let data_addr = state.base + state.data_g;
    if state.guard_mode && (data_addr - 4096..data_addr).contains(&addr) {
        let native_sp = unsafe { (*details).context.sp };
        let saved_x16 = unsafe { (native_sp as *const u64).read() };
        let saved_x17 = unsafe { ((native_sp + 8) as *const u64).read() };
        let ok = addr == data_addr - 16
            && state.logical_sp.load(Ordering::Acquire) == state.data_g
            && saved_x16 == unsafe { (*state.frame).x[16] }
            && saved_x17 == unsafe { (*state.frame).x[17] };
        let out = if ok {
            b"GUARD_PASS\n".as_slice()
        } else {
            b"GUARD_FAIL\n".as_slice()
        };
        unsafe {
            ndk_log::__android_log_write(
                4,
                c"RosettaGumNative".as_ptr(),
                if ok { c"GUARD_PASS" } else { c"GUARD_FAIL" }.as_ptr(),
            );
            libc::write(1, out.as_ptr().cast(), out.len());
            libc::_exit(if ok { 0 } else { 2 });
        }
    }
    let (page, executable) = if (code..code + 4096).contains(&addr) {
        (code, true)
    } else if (data_addr..data_addr + 4096).contains(&addr) {
        (data_addr, false)
    } else {
        return 0;
    };
    let mapped = crate::sys::raw_syscall(
        libc::SYS_mmap as u64,
        [
            page,
            4096,
            (libc::PROT_READ | libc::PROT_WRITE) as u64,
            (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED) as u64,
            u64::MAX,
            0,
        ],
    );
    if mapped != page as i64 {
        return 0;
    }
    if executable {
        unsafe {
            ptr::copy_nonoverlapping(OFFSET_CODE.as_ptr(), page as *mut u32, OFFSET_CODE.len())
        };
        let rc = crate::sys::raw_syscall(
            libc::SYS_mprotect as u64,
            [
                page,
                4096,
                (libc::PROT_READ | libc::PROT_EXEC) as u64,
                0,
                0,
                0,
            ],
        );
        if rc != 0 {
            return 0;
        }
        state.code_faults.fetch_add(1, Ordering::Release);
    } else {
        unsafe { (page as *mut u64).write_volatile(41) };
        state.data_faults.fetch_add(1, Ordering::Release);
    }
    1
}

unsafe extern "C" fn inspect(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<State>() };
    let frame = unsafe { &*state.frame };
    let cpu = unsafe { &mut *cpu };
    if state.bench_mode {
        let call = state.calls.fetch_add(1, Ordering::AcqRel);
        let data = (state.base + state.data_g) as *mut u64;
        let value = unsafe { data.read_volatile() };
        if call == 0 && value == 41 + BENCH_WARM && cpu.x[2] == 0 {
            unsafe {
                data.write_volatile(41);
                (*state.frame).x[0] = 0;
                (*state.frame).x[2] = BENCH_ITERATIONS;
            }
            state
                .bench_warm_transforms
                .store(state.transforms.load(Ordering::Acquire), Ordering::Release);
            *state.bench_start.lock().unwrap() = Some(Instant::now());
            ENTRY_PENDING.store(1, Ordering::Release);
            return;
        }
        let elapsed = state
            .bench_start
            .lock()
            .unwrap()
            .take()
            .map(|t| t.elapsed().as_nanos())
            .unwrap_or(0);
        let transforms = state.transforms.load(Ordering::Acquire);
        let ok = call == 1
            && value == 41 + BENCH_ITERATIONS
            && cpu.x[2] == 0
            && transforms == state.bench_warm_transforms.load(Ordering::Acquire);
        let message = format!(
            "BENCH_{}_{} native_ns={} gum_ns={} ratio_x100={} transforms={}\n",
            if state.bench_raw {
                "RAW"
            } else if state.bench_pair {
                "PAIR"
            } else {
                "OFFSET"
            },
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
    if state.offset_mode {
        let value = unsafe { *((state.base + state.data_g) as *const u64) };
        let stack_value = unsafe { *((state.base + state.data_g + 0xf0) as *const u64) };
        let ok = cpu.pc == state.target + 48
            && cpu.pc - state.base == 0x10000 + 48
            && cpu.x[0] == 42
            && cpu.x[1] == state.data_g
            && cpu.x[3] == 0x10000 + 48
            && cpu.x[4] == frame.sp
            && cpu.x[5] == 42
            && cpu.x[6] == 0x10000 + 48
            && cpu.x[7] == 43
            && cpu.x[8] == 0
            && cpu.x[16] == frame.x[16]
            && cpu.x[17] == frame.x[17]
            && state.logical_sp.load(Ordering::Acquire) == frame.sp
            && state.branch_pending.load(Ordering::Acquire) == 0
            && stack_value == 42
            && value == 43
            && (!state.fault_mode
                || (state.code_faults.load(Ordering::Acquire) >= 1
                    && state.data_faults.load(Ordering::Acquire) >= 1))
            && state.transforms.load(Ordering::Acquire) >= 1;
        if !ok {
            eprintln!(
                "offset: pc={:#x} want={:#x} x0={} x1={:#x} x4={:#x} want_sp={:#x} x5={} x7={} x8={} x16={:#x} x17={:#x} logical_sp={:#x} stack={} data={} transforms={}",
                cpu.pc,
                state.target + 40,
                cpu.x[0],
                cpu.x[1],
                cpu.x[4],
                frame.sp,
                cpu.x[5],
                cpu.x[7],
                cpu.x[8],
                cpu.x[16],
                cpu.x[17],
                state.logical_sp.load(Ordering::Acquire),
                stack_value,
                value,
                state.transforms.load(Ordering::Acquire),
            );
        }
        let out = match (state.fault_mode, ok) {
            (true, true) => b"FAULT_PASS\n".as_slice(),
            (true, false) => b"FAULT_FAIL\n".as_slice(),
            (false, true) => b"OFFSET_PASS\n".as_slice(),
            (false, false) => b"OFFSET_FAIL\n".as_slice(),
        };
        unsafe {
            ndk_log::__android_log_write(
                4, // android_LogPriority::ANDROID_LOG_INFO（NDK 头文件值）
                c"RosettaGumNative".as_ptr(),
                match (state.fault_mode, ok) {
                    (true, true) => c"FAULT_PASS",
                    (true, false) => c"FAULT_FAIL",
                    (false, true) => c"OFFSET_PASS",
                    (false, false) => c"OFFSET_FAIL",
                }
                .as_ptr(),
            );
            libc::write(1, out.as_ptr().cast(), out.len());
            libc::_exit(if ok { 0 } else { 2 });
        }
    }
    let call = state.calls.fetch_add(1, Ordering::AcqRel);
    let mut ok = cpu.pc == state.target;
    for i in 0..29 {
        ok &= cpu.x[i]
            == if i == 0 && call == 1 {
                0x555
            } else {
                frame.x[i]
            };
    }
    ok &= cpu.fp == frame.x[29] && cpu.lr == frame.x[30];
    ok &= cpu.nzcv & 0xf000_0000 == frame.nzcv;
    ok &= state.logical_sp.load(Ordering::Acquire) == frame.sp;
    ok &= GUEST_TPIDR.with(core::cell::Cell::get) == if call == 2 { 0xdead } else { 0xbeef };
    for i in 0..32 {
        ok &= unsafe { cpu.v[i].q } == frame.v[i];
    }
    let fpsr: u64;
    let fpcr: u64;
    unsafe {
        core::arch::asm!("mrs {v}, fpsr", v = out(reg) fpsr);
        core::arch::asm!("mrs {v}, fpcr", v = out(reg) fpcr);
    }
    ok &= fpsr & (1 << 27) != 0 && fpcr & (1 << 22) != 0;
    ok &= state.transforms.load(Ordering::Acquire) == 1;
    if call == 0 && ok {
        cpu.x[0] = 0x555;
        return;
    }
    if call == 1 && ok {
        // 同一原生线程、同一 Gum 缓存块上切到第二个 guest task。
        // 完整现场入口条件再次置位，已编译块不重新变换。
        unsafe {
            (*state.frame).x[0] = 0x777;
            (*state.frame).x[19] = 0x999;
            (*state.frame).sp = 0x3333_0000;
            for (i, reg) in (*state.frame).v.iter_mut().enumerate() {
                for (j, byte) in reg.iter_mut().enumerate() {
                    *byte = (i as u8)
                        .wrapping_mul(11)
                        .wrapping_add(j as u8)
                        .wrapping_add(7);
                }
            }
        }
        state.logical_sp.store(0x3333_0000, Ordering::Release);
        GUEST_TPIDR.with(|slot| slot.set(0xdead));
        ENTRY_PENDING.store(1, Ordering::Release);
        return;
    }
    ok &= call == 2;
    let out = if ok {
        b"PUBLIC_ENTRY_PASS\n".as_slice()
    } else {
        b"PUBLIC_ENTRY_FAIL\n".as_slice()
    };
    unsafe {
        ndk_log::__android_log_write(
            4,
            c"RosettaGumNative".as_ptr(),
            if ok {
                c"PUBLIC_ENTRY_PASS"
            } else {
                c"PUBLIC_ENTRY_FAIL"
            }
            .as_ptr(),
        );
        libc::write(1, out.as_ptr().cast(), out.len());
        libc::_exit(if ok { 0 } else { 2 });
    }
}

unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<State>() };
    let mut insn: *const gum::cs_insn = ptr::null();
    let mut first = true;
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        let instruction = unsafe { &*insn };
        if instruction.address == entry_stub as *const () as u64 {
            // follow_me 本身是 C 调用，会改写 x17；由跟踪中的入口块
            // 当场装载目标，再让 Gum 正常虚拟化原始 br x17。
            assert_ne!(
                unsafe {
                    gum::gum_arm64_writer_put_ldr_reg_u64(
                        (*output).writer.arm64,
                        gum::arm64_reg_ARM64_REG_X17,
                        state.target,
                    )
                },
                0
            );
        }
        if instruction.address == state.target && first {
            state.transforms.fetch_add(1, Ordering::Release);
            unsafe { emit_conditional_restore((*output).writer.arm64, state) };
        }
        first = false;
        if state.bench_mode {
            if instruction.address == state.target {
                if state.bench_raw {
                    unsafe { gum::gum_stalker_iterator_keep(iterator) };
                } else if state.bench_pair {
                    unsafe { emit_bench_pair_load((*output).writer.arm64, state.base) };
                } else {
                    unsafe { emit_offset_access((*output).writer.arm64, state.base, false) };
                }
                continue;
            }
            if instruction.address == state.target + 8 {
                if state.bench_raw {
                    unsafe { gum::gum_stalker_iterator_keep(iterator) };
                } else if state.bench_pair {
                    unsafe { emit_bench_pair_store((*output).writer.arm64) };
                } else {
                    unsafe { emit_offset_access((*output).writer.arm64, state.base, true) };
                }
                continue;
            }
            if instruction.address == state.target + 20 {
                unsafe {
                    gum::gum_stalker_iterator_put_callout(iterator, Some(inspect), data, None)
                };
                continue;
            }
            unsafe { gum::gum_stalker_iterator_keep(iterator) };
            continue;
        }
        if state.offset_mode {
            if instruction.address == state.target {
                unsafe { emit_offset_access((*output).writer.arm64, state.base, false) };
                continue;
            }
            if instruction.address == state.target + 8 {
                unsafe { emit_offset_access((*output).writer.arm64, state.base, true) };
                continue;
            }
            if instruction.address == state.target + 12 {
                unsafe { emit_sp_read((*output).writer.arm64, state) };
                continue;
            }
            if instruction.address == state.target + 16 {
                unsafe { emit_sp_store_preindex((*output).writer.arm64, state) };
                continue;
            }
            if instruction.address == state.target + 20 {
                unsafe { emit_sp_load((*output).writer.arm64, state) };
                continue;
            }
            if instruction.address == state.target + 24 {
                unsafe { emit_sp_add((*output).writer.arm64, state) };
                continue;
            }
            if instruction.address == state.target + 28 {
                unsafe { emit_atomic_base((*output).writer.arm64, state.base, false) };
                unsafe { gum::gum_stalker_iterator_keep(iterator) };
                continue;
            }
            if instruction.address == state.target + 36 {
                unsafe { gum::gum_stalker_iterator_keep(iterator) };
                unsafe { emit_atomic_base((*output).writer.arm64, state.base, true) };
                continue;
            }
            if instruction.address == state.target + 40 {
                assert_ne!(
                    unsafe {
                        gum::gum_arm64_writer_put_ldr_reg_u64(
                            (*output).writer.arm64,
                            xreg(6),
                            0x10000 + 48,
                        )
                    },
                    0
                );
                continue;
            }
            if instruction.address == state.target + 44 {
                unsafe { emit_indirect_branch_prepare((*output).writer.arm64, state) };
                unsafe { gum::gum_stalker_iterator_keep(iterator) };
                continue;
            }
            if instruction.address == state.target + 48 {
                unsafe { emit_indirect_branch_restore((*output).writer.arm64, state) };
                unsafe {
                    gum::gum_stalker_iterator_put_callout(iterator, Some(inspect), data, None)
                };
                break;
            }
        }
        if instruction.address == state.target {
            unsafe { gum::gum_stalker_iterator_put_callout(iterator, Some(inspect), data, None) };
            continue;
        }
        unsafe { gum::gum_stalker_iterator_keep(iterator) };
    }
}

/// 在本线程以原生栈起跑。x30 被设置为源入口，符合 AAPCS64 的返回地址语义；
/// Gum 的公开 follow_me 会从调用点返回地址开始建立跟踪。
pub fn run_public_entry_probe() -> ! {
    let fault_mode = std::env::args().any(|arg| arg == "--fault");
    let guard_mode = std::env::args().any(|arg| arg == "--guard");
    let bench_raw = std::env::args().any(|arg| arg == "--bench-raw");
    let bench_pair = std::env::args().any(|arg| arg == "--bench-pair");
    let bench_mode = bench_raw || bench_pair || std::env::args().any(|arg| arg == "--bench");
    let offset_mode =
        guard_mode || fault_mode || bench_mode || std::env::args().any(|arg| arg == "--offset");
    run_probe(
        offset_mode,
        fault_mode,
        guard_mode,
        bench_mode,
        bench_raw,
        bench_pair,
        None,
    )
}

/// JNI 探针入口：Android Service 已经预留自身的 256 GiB 窗口。
/// guest 代码始终在该 Service 进程的原生线程执行。
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runOffsetNative(
    _env: *mut c_void,
    _klass: *mut c_void,
    base: i64,
) {
    assert!(base > 0 && (base as u64) & 4095 == 0);
    run_probe(true, false, false, false, false, false, Some(base as u64))
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runBenchNative(
    _env: *mut c_void,
    _klass: *mut c_void,
    base: i64,
    kind: i32,
) {
    assert!(base > 0 && (base as u64) & 4095 == 0);
    assert!((0..=2).contains(&kind));
    run_probe(
        true,
        false,
        false,
        true,
        kind == 1,
        kind == 2,
        Some(base as u64),
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runFaultNative(
    _env: *mut c_void,
    _klass: *mut c_void,
    base: i64,
) {
    assert!(base > 0 && (base as u64) & 4095 == 0);
    run_probe(true, true, false, false, false, false, Some(base as u64))
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runGuardNative(
    _env: *mut c_void,
    _klass: *mut c_void,
    base: i64,
) {
    assert!(base > 0 && (base as u64) & 4095 == 0);
    run_probe(true, false, true, false, false, false, Some(base as u64))
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runEntryNative(
    _env: *mut c_void,
    _klass: *mut c_void,
) {
    run_probe(false, false, false, false, false, false, None)
}

fn run_probe(
    offset_mode: bool,
    fault_mode: bool,
    guard_mode: bool,
    bench_mode: bool,
    bench_raw: bool,
    bench_pair: bool,
    external_base: Option<u64>,
) -> ! {
    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    assert!(!fault_mode || !bench_mode);
    let (base, target, data_g, bench_native_ns) = if offset_mode {
        let base = if let Some(base) = external_base {
            base
        } else {
            let name = b"gum-offset-floor\0";
            let fd = unsafe {
                libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) as i32
            };
            assert!(fd >= 0);
            let cap = 16usize << 30;
            let floor = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    cap,
                    libc::PROT_NONE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            assert_ne!(floor, libc::MAP_FAILED);
            floor as u64
        };
        let code_g = 0x10000u64;
        let data_g = 2u64 << 30;
        let code = (base + code_g) as *mut c_void;
        let data = (base + data_g) as *mut c_void;
        if !fault_mode {
            let mapped_code = unsafe {
                libc::mmap(
                    code,
                    4096,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                    -1,
                    0,
                )
            };
            assert_eq!(mapped_code, code);
            let mapped_data = unsafe {
                libc::mmap(
                    data,
                    4096,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                    -1,
                    0,
                )
            };
            assert_eq!(mapped_data, data);
            unsafe { (data as *mut u64).write(41) };
        }
        // 对照 .tools/research/offset_guest.S，经 NDK assembler 核对。
        let code_words: &[u32] = if bench_mode {
            &[
                0xf940_0020,
                0x9100_0400,
                0xf900_0020,
                0xf100_0442,
                0x54ff_ff81,
                0xd400_0001,
                0x17ff_fffa,
            ]
        } else {
            &OFFSET_CODE
        };
        if !fault_mode {
            unsafe {
                ptr::copy_nonoverlapping(code_words.as_ptr(), code.cast::<u32>(), code_words.len())
            };
            assert_eq!(
                unsafe { libc::mprotect(code, 4096, libc::PROT_READ | libc::PROT_EXEC) },
                0
            );
        }
        let bench_native_ns = if bench_mode {
            let native_code = unsafe {
                libc::mmap(
                    (base + code_g + 4096) as *mut c_void,
                    4096,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                    -1,
                    0,
                )
            };
            assert_eq!(native_code as u64, base + code_g + 4096);
            let native_words = [
                0xf940_0020,
                0x9100_0400,
                0xf900_0020,
                0xf100_0442,
                0x54ff_ff81,
                0xd65f_03c0,
            ];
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
            let native: unsafe extern "C" fn(u64, *mut u64, u64) -> u64 =
                unsafe { core::mem::transmute(native_code) };
            let start = Instant::now();
            unsafe { native(0, data.cast::<u64>(), BENCH_ITERATIONS) };
            let elapsed = start.elapsed().as_nanos();
            assert_eq!(
                unsafe { data.cast::<u64>().read_volatile() },
                41 + BENCH_ITERATIONS
            );
            unsafe { data.cast::<u64>().write_volatile(41) };
            elapsed
        } else {
            0
        };
        (base, base + code_g, data_g, bench_native_ns)
    } else {
        (0, guest_target as *const () as u64, 0, 0)
    };
    let mut frame = Box::new(EntryFrame {
        x: [0; 31],
        sp: 0x2222_0000,
        pc: target,
        nzcv: 0x4000_0000,
        fpsr: 1 << 27,
        fpcr: 1 << 22,
        v: [[0; 16]; 32],
    });
    for i in 0..31 {
        frame.x[i] = 0x100 + i as u64;
    }
    if offset_mode {
        frame.x[0] = 0;
        frame.x[1] = if bench_raw { base + data_g } else { data_g };
        frame.x[3] = 0x10000 + 48;
        frame.sp = data_g + if guard_mode { 0 } else { 0x100 };
        if bench_mode {
            frame.x[2] = BENCH_WARM;
        }
    }
    for (i, reg) in frame.v.iter_mut().enumerate() {
        for (j, byte) in reg.iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(11).wrapping_add(j as u8);
        }
    }
    let frame = Box::leak(frame) as *mut EntryFrame;
    let state = Box::into_raw(Box::new(State {
        target,
        frame,
        base,
        data_g,
        offset_mode,
        fault_mode,
        guard_mode,
        code_faults: AtomicUsize::new(0),
        data_faults: AtomicUsize::new(0),
        bench_mode,
        bench_raw,
        bench_pair,
        bench_native_ns,
        bench_start: Mutex::new(None),
        bench_warm_transforms: AtomicUsize::new(0),
        logical_sp: AtomicU64::new(unsafe { (*frame).sp }),
        saved_x3: AtomicU64::new(0),
        branch_pending: AtomicU64::new(0),
        calls: AtomicUsize::new(0),
        transforms: AtomicUsize::new(0),
    }));
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    let transformer = unsafe {
        gum::gum_stalker_transformer_make_from_callback(Some(transform), state.cast(), None)
    };
    assert!(!transformer.is_null());
    if fault_mode || guard_mode {
        let exceptor = unsafe { gum::gum_exceptor_obtain() };
        assert!(!exceptor.is_null());
        unsafe { gum::gum_exceptor_add(exceptor, Some(resolve_probe_fault), state.cast()) };
    }
    GUEST_TPIDR.with(|slot| slot.set(0xbeef));
    let follow = gum::gum_stalker_follow_me as *const () as u64;
    let stub = entry_stub as *const () as u64;
    unsafe {
        core::arch::asm!(
            "mov x30, x15",
            "br x16",
            in("x0") stalker as u64,
            in("x1") transformer as u64,
            in("x2") 0u64,
            in("x15") stub,
            in("x16") follow,
            in("x17") target,
            options(noreturn),
        )
    }
}
