//! Gum 的类型和函数来自 bindgen；本层只处理所有权与回调时序。

use core::{ffi::c_void, mem::offset_of, ptr::NonNull};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, OnceLock, RwLock, RwLockReadGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crate::cbinding::gum;

mod exclusive;
pub(crate) mod fault_sites;
mod memory;

#[cfg(feature = "direct-probes")]
pub mod entry_public_probe;

#[cfg(feature = "direct-probes")]
pub mod transform_dump_probe;

#[cfg(feature = "direct-probes")]
pub mod interrupt_safe_probe;

#[cfg(feature = "direct-probes")]
pub mod vector_minimal_probe;

#[cfg(feature = "direct-probes")]
pub mod branch_offset_probe;

#[cfg(feature = "direct-probes")]
pub mod call_return_probe;

#[cfg(feature = "direct-probes")]
pub mod invalid_code_probe;

#[cfg(feature = "direct-probes")]
pub mod direct_call_probe;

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
    static LOGICAL_SP: Cell<u64> = const { Cell::new(0) };
    static BAD_GUEST_ADDRESS: Cell<u64> = const { Cell::new(0) };
    static INTERRUPT_FLAG_PTR: Cell<*const u32> = const { Cell::new(core::ptr::null()) };
    static ACTIVE_TRANSFORMS: RefCell<Vec<*const CallbackState>> = const { RefCell::new(Vec::new()) };
    #[cfg(feature = "device-probes")]
    static EXIT_STACK: Cell<u64> = const { Cell::new(0) };
    #[cfg(feature = "device-probes")]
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

#[cfg(feature = "device-probes")]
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
pub(crate) struct EntryFrame {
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

struct CallbackState {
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
    #[cfg(feature = "device-probes")]
    exit_target: AtomicU64,
    guest_lo: AtomicU64,
    guest_hi: AtomicU64,
    code_native_base: AtomicU64,
    code_logical_base: AtomicU64,
    code_mapping_size: AtomicU64,
    dispatch_target: AtomicU64,
    #[cfg(feature = "direct-probes")]
    guest_transforms: AtomicU64,
    #[cfg(feature = "direct-probes")]
    interrupt_probe: AtomicBool,
}

struct TransformReadGuard<'a> {
    state: *const CallbackState,
    _guard: Option<RwLockReadGuard<'a, ()>>,
}

impl<'a> TransformReadGuard<'a> {
    fn new(state: &'a CallbackState) -> Self {
        let pointer = state as *const CallbackState;
        let nested = ACTIVE_TRANSFORMS.with(|active| active.borrow().contains(&pointer));
        let guard = (!nested).then(|| {
            state
                .transform_gate
                .read()
                .expect("guest transform gate poisoned")
        });
        ACTIVE_TRANSFORMS.with(|active| active.borrow_mut().push(pointer));
        Self {
            state: pointer,
            _guard: guard,
        }
    }
}

impl Drop for TransformReadGuard<'_> {
    fn drop(&mut self) {
        ACTIVE_TRANSFORMS.with(|active| {
            assert_eq!(active.borrow_mut().pop(), Some(self.state));
        });
    }
}

#[derive(Clone, Copy)]
struct CodeRange {
    start: u64,
    end: u64,
}

#[derive(Clone, Copy)]
struct CompiledBlock {
    end: u64,
    #[cfg(feature = "direct-probes")]
    body: u64,
    valid: bool,
    entry_capable: bool,
}

impl CallbackState {
    #[cfg(feature = "direct-probes")]
    fn record_guest_transform(&self) {
        self.guest_transforms.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(not(feature = "direct-probes"))]
    fn record_guest_transform(&self) {}

    #[cfg(feature = "direct-probes")]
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

struct SyscallSite {
    state: *const CallbackState,
    source_pc: u64,
}

#[cfg(feature = "device-probes")]
struct RestoreSite {
    source_pc: u64,
}

struct TlsWriteSite {
    source_register: u32,
}

const MASK_TPIDR: u32 = 0xffff_ffe0;
const MRS_TPIDR_EL0: u32 = 0xd53b_d040;
const MSR_TPIDR_EL0: u32 = 0xd51b_d040;
const MRS_TPIDRRO_EL0: u32 = 0xd53b_d060;
const ARM64_NOP: u32 = 0xd503_201f;

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
fn current_tid() -> u64 {
    crate::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as u64
}

#[cfg(not(all(target_arch = "aarch64", target_os = "android")))]
fn current_tid() -> u64 {
    0
}

fn gum_register(index: u32) -> gum::arm64_reg {
    match index {
        0..=28 => gum::arm64_reg_ARM64_REG_X0 + index,
        29 => gum::arm64_reg_ARM64_REG_FP,
        30 => gum::arm64_reg_ARM64_REG_LR,
        _ => unreachable!("A64 XZR has no Gum register"),
    }
}

/// 在 Stalker 已跟踪的目标块入口恢复客体寄存器。硬件 SP 始终保留原生栈。
unsafe fn emit_full_entry(writer: *mut gum::GumArm64Writer, frame: *const EntryFrame) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x9 = gum_register(9);
    // 固定 Gum 17.17.0 公开 GumArm64IndexMode 的 signed-offset 值。
    let signed_offset: gum::GumArm64IndexMode = 2;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, frame as u64) },
        0
    );
    for (offset, msr) in [
        (offset_of!(EntryFrame, nzcv), 0u32),
        (offset_of!(EntryFrame, fpsr), 0xd51b_4429u32),
        (offset_of!(EntryFrame, fpcr), 0xd51b_4409u32),
    ] {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x9, x16, offset as u64) },
            0,
        );
        if msr == 0 {
            unsafe { gum::gum_arm64_writer_put_mov_nzcv_reg(writer, x9) };
        } else {
            unsafe { gum::gum_arm64_writer_put_instruction(writer, msr) };
        }
    }
    for index in 0..16u32 {
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_ldp_reg_reg_reg_offset(
                    writer,
                    gum::arm64_reg_ARM64_REG_Q0 + 2 * index,
                    gum::arm64_reg_ARM64_REG_Q0 + 2 * index + 1,
                    x16,
                    (offset_of!(EntryFrame, v) + 32 * index as usize) as i64,
                    signed_offset,
                )
            },
            0,
        );
    }
    for index in [0u32, 2, 4, 6, 8, 10, 12, 14, 18, 20, 22, 24, 26, 28] {
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_ldp_reg_reg_reg_offset(
                    writer,
                    gum_register(index),
                    gum_register(index + 1),
                    x16,
                    (8 * index) as i64,
                    signed_offset,
                )
            },
            0,
        );
    }
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, gum_register(30), x16, 240) },
        0,
    );
    // 最后才恢复 x16；无 writeback，读取基址和写回 x16/x17 同指令完成。
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_ldp_reg_reg_reg_offset(
                writer,
                x16,
                gum_register(17),
                x16,
                128,
                signed_offset,
            )
        },
        0,
    );
}

unsafe fn emit_conditional_entry(writer: *mut gum::GumArm64Writer, state: &CallbackState) {
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let labels = Box::new(EntryLabels {
        skip: 0,
        done: 0,
        after: 0,
    });
    let skip = core::ptr::addr_of!(labels.skip).cast::<c_void>();
    let done = core::ptr::addr_of!(labels.done).cast::<c_void>();
    state
        .entry_labels
        .lock()
        .expect("entry label registry poisoned")
        .push(labels);
    let pending = ENTRY_PENDING.with(|slot| slot.as_ptr() as u64);
    let frame = ENTRY_FRAME.with(Cell::get);
    assert!(!frame.is_null());
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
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
        0,
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    unsafe { emit_full_entry(writer, frame) };
    unsafe { gum::gum_arm64_writer_put_b_label(writer, done) };
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, skip) }, 0);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, done) }, 0);
}

pub struct Stalker {
    gum: NonNull<gum::GumStalker>,
    transformer: NonNull<gum::GumStalkerTransformer>,
    // Gum callouts retain pointers into this allocation until unfollow and GC.
    _state: Box<CallbackState>,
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

unsafe extern "C" fn destroy_site(data: *mut c_void) {
    if !data.is_null() {
        // SAFETY: The transformer allocates this site once and transfers it to Gum.
        drop(unsafe { Box::from_raw(data.cast::<SyscallSite>()) });
    }
}

#[cfg(feature = "device-probes")]
unsafe extern "C" fn destroy_restore_site(data: *mut c_void) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(data.cast::<RestoreSite>()) });
    }
}

unsafe extern "C" fn destroy_tls_write_site(data: *mut c_void) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(data.cast::<TlsWriteSite>()) });
    }
}

unsafe extern "C" fn write_guest_tls(context: *mut gum::GumCpuContext, data: *mut c_void) {
    let site = unsafe { &*data.cast::<TlsWriteSite>() };
    let cpu = unsafe { &*context };
    let value = match site.source_register {
        0..=28 => cpu.x[site.source_register as usize],
        29 => cpu.fp,
        30 => cpu.lr,
        31 => 0,
        _ => unreachable!(),
    };
    GUEST_TLS.with(|slot| slot.set(value));
}

#[cfg(feature = "direct-probes")]
unsafe extern "C" fn interrupt_probe_hit(_context: *mut gum::GumCpuContext, _data: *mut c_void) {
    let marker = b"unexpected: live-loop invalidation reached callout\n";
    unsafe { libc::write(2, marker.as_ptr().cast(), marker.len()) };
    unsafe { libc::_exit(2) };
}

#[cfg(feature = "device-probes")]
unsafe extern "C" fn restore_x17(context: *mut gum::GumCpuContext, data: *mut c_void) {
    let site = unsafe { &*data.cast::<RestoreSite>() };
    PENDING_RESUME.with(|pending| {
        let value = pending.get();
        if value.active && value.pc == site.source_pc {
            unsafe { (*context).x[17] = value.x17 };
            pending.set(ResumePending {
                active: false,
                ..value
            });
        }
    });
}

unsafe extern "C" fn on_syscall(context: *mut gum::GumCpuContext, data: *mut c_void) {
    // SAFETY: Gum owns the callout and retains data until destroy_site runs.
    let site = unsafe { &*data.cast::<SyscallSite>() };
    let state = unsafe { &*site.state };
    let cpu = unsafe { &mut *context };
    let logical_sp = LOGICAL_SP.with(Cell::get);
    let mut frame = RosettaSyscallFrame {
        pc: site.source_pc,
        sp: if logical_sp == 0 { cpu.sp } else { logical_sp },
        nzcv: cpu.nzcv,
        x: [0; 31],
        v: [[0; 16]; 32],
    };
    frame.x[..29].copy_from_slice(&cpu.x);
    frame.x[29] = cpu.fp;
    frame.x[30] = cpu.lr;
    for (dst, src) in frame.v.iter_mut().zip(cpu.v.iter()) {
        // SAFETY: q is the 16-byte arm64 vector view in the generated union.
        *dst = unsafe { src.q };
    }
    // SAFETY: The caller owns the handler and user pointer for the session lifetime.
    unsafe { (state.handler)(&mut frame, state.user) };
    #[cfg(feature = "direct-probes")]
    {
        cpu.pc = frame.pc;
    }
    if logical_sp == 0 {
        cpu.sp = frame.sp;
    } else {
        LOGICAL_SP.with(|slot| slot.set(frame.sp));
    }
    cpu.nzcv = frame.nzcv;
    cpu.x.copy_from_slice(&frame.x[..29]);
    cpu.fp = frame.x[29];
    cpu.lr = frame.x[30];
    for (dst, src) in cpu.v.iter_mut().zip(frame.v.iter()) {
        dst.q = *src;
    }
}

/// syscall callout 正常返回后才判断是否切换，避免跳过 Gum 的收尾。
/// 快路径只借用已压栈的 x16/x17；切换路径的客体现场已经交给 sentry。
unsafe fn emit_switch_tail(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    label: *const c_void,
) {
    let dispatch = state.dispatch_target.load(Ordering::Acquire);
    if dispatch == 0 {
        return;
    }
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let x18 = gum::arm64_reg_ARM64_REG_X18;
    let sp = gum::arm64_reg_ARM64_REG_SP;
    let pending = SWITCH_PENDING.with(|slot| slot.as_ptr() as u64);
    let native_stack = NATIVE_STACK_TOP.with(|slot| slot.as_ptr() as u64);
    let host_x18 = HOST_X18.with(|slot| slot.as_ptr() as u64);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, pending) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x16, 0) },
        0
    );
    unsafe { gum::gum_arm64_writer_put_cbz_reg_label(writer, x17, label) };
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, host_x18) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x18, x16, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, native_stack) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x16, x16, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_add_reg_reg_imm(writer, sp, x16, 0) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, dispatch) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_br_reg_no_auth(writer, x16) },
        0
    );
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, label) }, 0);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
}

unsafe extern "C" fn on_safe_point(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<CallbackState>() };
    if let Some(handler) = state.safe_point_handler.get() {
        unsafe { handler(cpu, state.user) };
    }
}

unsafe fn emit_safe_point(
    iterator: *mut gum::GumStalkerIterator,
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
) {
    let labels = Box::new(EntryLabels {
        skip: 0,
        done: 0,
        after: 0,
    });
    let skip = core::ptr::addr_of!(labels.skip).cast::<c_void>();
    let done = core::ptr::addr_of!(labels.done).cast::<c_void>();
    let after = core::ptr::addr_of!(labels.after).cast::<c_void>();
    state
        .entry_labels
        .lock()
        .expect("安全点标签表损坏")
        .push(labels);
    let flag_slot = INTERRUPT_FLAG_PTR.with(|slot| slot.as_ptr() as u64);
    let x16 = gum::arm64_reg_ARM64_REG_X16;
    let x17 = gum::arm64_reg_ARM64_REG_X17;
    let w17 = gum::arm64_reg_ARM64_REG_W17;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, flag_slot) },
        0
    );
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x16, x16, 0) },
        0
    );
    unsafe { gum::gum_arm64_writer_put_cbz_reg_label(writer, x16, skip) };
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, w17, x16, 0) },
        0
    );
    unsafe { gum::gum_arm64_writer_put_cbz_reg_label(writer, w17, skip) };
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    unsafe {
        gum::gum_stalker_iterator_put_callout(
            iterator,
            Some(on_safe_point),
            state as *const _ as *mut c_void,
            None,
        )
    };
    unsafe { emit_switch_tail(writer, state, after) };
    unsafe { gum::gum_arm64_writer_put_b_label(writer, done) };
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, skip) }, 0);
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17) },
        0
    );
    assert_ne!(unsafe { gum::gum_arm64_writer_put_label(writer, done) }, 0);
}

#[allow(unused_variables, unused_assignments)] // `first` is consumed only by device probes.
unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<CallbackState>() };
    #[cfg(feature = "direct-probes")]
    let body_pc = CallbackState::initial_body_pc(output);
    let _transform_gate = TransformReadGuard::new(state);
    let code = {
        let snapshot = state.code.read().expect("guest code registry poisoned");
        Arc::clone(&snapshot)
    };
    let guest_lo = state.guest_lo.load(Ordering::Acquire);
    let guest_hi = state.guest_hi.load(Ordering::Acquire);
    let mut insn: *const gum::cs_insn = core::ptr::null();
    let mut first = true;
    let mut block_start = None;
    let mut block_end = 0;
    let mut previous_guest_domain = false;
    let mut entry_capable = false;
    // 块内访存 run 摊销状态;块翻译结束(或任何非 run 路径)前必须 flush。
    let mut run = memory::RunState::default();
    loop {
        if previous_guest_domain && (block_end & 4095) == 0 && block_end <= guest_hi {
            // Gum 会在 iterator_next() 里读下一条源指令。先结束当前页，
            // 让冷路径校验下一页，再交给解码器。
            unsafe {
                gum::gum_stalker_iterator_set_continuation(iterator, block_end as *const c_void)
            };
            break;
        }
        if unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } == 0 {
            break;
        }
        // AArch64 SVC: fixed bits 0xd4000001, immediate in bits 5..20.
        let instruction = unsafe { &*insn };
        let word = u32::from_le_bytes(instruction.bytes[..4].try_into().expect("A64 instruction"));
        let guest = CallbackState::contains(&code, instruction.address);
        previous_guest_domain = guest_lo <= instruction.address && instruction.address < guest_hi;
        if block_start.is_none() {
            block_start = Some(instruction.address);
        }
        block_end = instruction.address + u64::from(instruction.size);
        if first && guest && ENTRY_SOURCE.with(Cell::get) == instruction.address {
            unsafe { emit_conditional_entry((*output).writer.arm64, state) };
            entry_capable = true;
        }
        if first && guest && state.safe_point_handler.get().is_some() {
            unsafe { emit_safe_point(iterator, (*output).writer.arm64, state) };
        }
        #[cfg(feature = "device-probes")]
        if first && guest {
            let site = Box::new(RestoreSite {
                source_pc: instruction.address,
            });
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(restore_x17),
                    Box::into_raw(site).cast(),
                    Some(destroy_restore_site),
                )
            };
        }
        #[cfg(feature = "direct-probes")]
        if first && guest && state.interrupt_probe.load(Ordering::Acquire) {
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(interrupt_probe_hit),
                    core::ptr::null_mut(),
                    None,
                )
            };
        }
        first = false;
        if guest {
            if let Some(plan) = exclusive::plan(state, &code, instruction, word) {
                run.flush(unsafe { (*output).writer.arm64 });
                let end =
                    unsafe { exclusive::emit(iterator, (*output).writer.arm64, state, &plan) };
                block_end = end;
                if end != instruction.address + 16 {
                    break;
                }
                continue;
            }
        }
        if guest && instruction.size == 4 && (word & !0x001f_ffe0) == 0xd400_0001 {
            run.flush(unsafe { (*output).writer.arm64 });
            let site = Box::new(SyscallSite {
                state: data.cast::<CallbackState>(),
                source_pc: instruction.address,
            });
            let site = Box::into_raw(site);
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(on_syscall),
                    site.cast(),
                    Some(destroy_site),
                );
                emit_switch_tail((*output).writer.arm64, state, site.cast());
            }
            #[cfg(feature = "device-probes")]
            let target = state.exit_target.load(Ordering::Acquire);
            #[cfg(feature = "device-probes")]
            if target != 0 {
                // SAFETY: output is Gum's arm64 writer for this transformer callback.
                let writer = unsafe { (*output).writer.arm64 };
                let stack_top = EXIT_STACK.with(Cell::get);
                if stack_top != 0 {
                    let written = unsafe {
                        gum::gum_arm64_writer_put_ldr_reg_u64(
                            writer,
                            gum::arm64_reg_ARM64_REG_X19,
                            stack_top,
                        )
                    };
                    assert_ne!(written, 0, "Gum 未能写入 worker 原生栈地址");
                }
                unsafe { gum::gum_arm64_writer_put_branch_address(writer, target) };
            }
        } else if guest
            && ((word & MASK_TPIDR) == MRS_TPIDR_EL0 || (word & MASK_TPIDR) == MRS_TPIDRRO_EL0)
        {
            run.flush(unsafe { (*output).writer.arm64 });
            let target = word & 31;
            let writer = unsafe { (*output).writer.arm64 };
            if target == 31 {
                unsafe { gum::gum_arm64_writer_put_instruction(writer, ARM64_NOP) };
            } else {
                let reg = gum_register(target);
                let address = GUEST_TLS.with(|slot| slot.as_ptr() as u64);
                assert_ne!(
                    unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, reg, address) },
                    0
                );
                // The source is this native thread's bionic TLS cell; both
                // instructions write only the guest destination register.
                assert_ne!(
                    unsafe { gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, reg, reg, 0) },
                    0
                );
            }
        } else if guest && (word & MASK_TPIDR) == MSR_TPIDR_EL0 {
            run.flush(unsafe { (*output).writer.arm64 });
            let site = Box::new(TlsWriteSite {
                source_register: word & 31,
            });
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(write_guest_tls),
                    Box::into_raw(site).cast(),
                    Some(destroy_tls_write_site),
                )
            };
        } else if guest
            && (instruction.id == gum::arm64_insn_ARM64_INS_HLT
                || instruction.id == gum::arm64_insn_ARM64_INS_INVALID
                || word == 0)
        {
            let writer = unsafe { (*output).writer.arm64 };
            run.flush(writer);
            let source_pc = state.code_logical_base.load(Ordering::Acquire)
                + (instruction.address - state.code_native_base.load(Ordering::Acquire));
            fault_sites::record(
                unsafe { (*writer).pc },
                fault_sites::FaultSite {
                    source_pc,
                    kind: fault_sites::FaultKind::Unsupported,
                },
            );
            unsafe { gum::gum_arm64_writer_put_brk_imm(writer, crate::consts::BRK_TAG_UNSUPPORTED) };
        } else if guest
            && unsafe {
                memory::rewrite((*output).writer.arm64, state, instruction, word, &mut run)
            }
        {
        } else if !guest && guest_lo <= instruction.address && instruction.address < guest_hi {
            // Guest code outside the executable registry faults at its logical PC.
            let writer = unsafe { (*output).writer.arm64 };
            run.flush(writer);
            let source_pc = state.code_logical_base.load(Ordering::Acquire)
                + (instruction.address - state.code_native_base.load(Ordering::Acquire));
            fault_sites::record(
                unsafe { (*writer).pc },
                fault_sites::FaultSite {
                    source_pc,
                    kind: fault_sites::FaultKind::Code,
                },
            );
            unsafe { gum::gum_arm64_writer_put_brk_imm(writer, crate::consts::BRK_TAG_BOUNDS) };
        } else {
            // 原样保留的指令:run 激活时只允许白名单穿过,其余先 flush。
            if run.is_active() && !memory::verbatim_run_safe(word, run.base()) {
                run.flush(unsafe { (*output).writer.arm64 });
            }
            unsafe { gum::gum_stalker_iterator_keep(iterator) };
        }
    }
    run.flush(unsafe { (*output).writer.arm64 });
    if let Some(start) = block_start {
        if CallbackState::contains(&code, start) {
            state.record_guest_transform();
            state
                .compiled
                .lock()
                .expect("guest block registry poisoned")
                .entry(current_tid())
                .or_default()
                .insert(
                    start,
                    CompiledBlock {
                        end: block_end,
                        #[cfg(feature = "direct-probes")]
                        body: body_pc,
                        valid: true,
                        entry_capable,
                    },
                );
        }
    }
}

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
        #[cfg(feature = "direct-probes")]
        eprintln!("invalidate: targets={}", targets.len());
        for (tid, pc) in targets {
            #[cfg(feature = "direct-probes")]
            eprintln!("invalidate: gum tid={tid} pc={pc:#x}");
            unsafe {
                gum::gum_stalker_invalidate_for_thread(self.gum.as_ptr(), tid, pc as *const c_void)
            };
            #[cfg(feature = "direct-probes")]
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
            #[cfg(feature = "device-probes")]
            exit_target: AtomicU64::new(0),
            guest_lo: AtomicU64::new(0),
            guest_hi: AtomicU64::new(0),
            code_native_base: AtomicU64::new(0),
            code_logical_base: AtomicU64::new(0),
            code_mapping_size: AtomicU64::new(0),
            dispatch_target: AtomicU64::new(0),
            #[cfg(feature = "direct-probes")]
            guest_transforms: AtomicU64::new(0),
            #[cfg(feature = "direct-probes")]
            interrupt_probe: AtomicBool::new(false),
        });
        let data = (&*state as *const CallbackState)
            .cast_mut()
            .cast::<c_void>();
        let gum = NonNull::new(unsafe { gum::gum_stalker_new() })?;
        let transformer = NonNull::new(unsafe {
            gum::gum_stalker_transformer_make_from_callback(Some(transform), data, None)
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
        let host_x18: u64 = {
            let value: u64;
            unsafe { core::arch::asm!("mov {value}, x18", value = out(reg) value) };
            value
        };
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
        #[cfg(feature = "device-probes")]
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

    #[cfg(feature = "device-probes")]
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

    #[cfg(feature = "direct-probes")]
    pub fn guest_transform_count(&self) -> u64 {
        self._state.guest_transforms.load(Ordering::Acquire)
    }

    #[cfg(feature = "direct-probes")]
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

    #[cfg(feature = "direct-probes")]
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

    #[cfg(feature = "direct-probes")]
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
    #[cfg(feature = "direct-probes")]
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

    #[cfg(feature = "direct-probes")]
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
        #[cfg(feature = "direct-probes")]
        eprintln!("invalidate: acquire code write");
        let code = self
            ._state
            .code
            .write()
            .expect("guest code registry poisoned");
        #[cfg(feature = "direct-probes")]
        eprintln!("invalidate: got code write");
        let targets = self.invalidation_targets(start, end);
        #[cfg(feature = "direct-probes")]
        eprintln!("invalidate: got target list");
        drop(code);
        drop(transform_gate);
        self.invalidate_targets(targets);
        true
    }

    #[cfg(feature = "direct-probes")]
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

    #[cfg(not(feature = "direct-probes"))]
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

    #[cfg(not(feature = "direct-probes"))]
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

    #[cfg(not(feature = "direct-probes"))]
    pub fn is_registered_code(&self, native_pc: u64) -> bool {
        let code = self
            ._state
            .code
            .read()
            .expect("guest code registry poisoned");
        CallbackState::contains(&code, native_pc)
    }

    #[cfg(feature = "device-probes")]
    pub fn set_exit_target(&self, target: u64) -> bool {
        if target & 3 != 0 || self.started.load(Ordering::Acquire) {
            return false;
        }
        self._state.exit_target.store(target, Ordering::Release);
        true
    }

    #[cfg(feature = "device-probes")]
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

#[cfg(feature = "window-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runProductWindowNative(
    _env: *mut c_void,
    _klass: *mut c_void,
) {
    use crate::{cbinding::ndk_log, guest_memory, sys::raw_syscall};
    use std::ffi::CString;

    const LOGICAL_PAGE: u64 = 2 << 30;
    let bounds = guest_memory::bounds();
    let host = guest_memory::host_address(LOGICAL_PAGE, 4096);
    let base = guest_memory::host_bounds()
        .map(|(base, _)| base)
        .unwrap_or(0);
    let mut ok = false;
    if let (Some((0, limit)), Some(host)) = (bounds, host) {
        let name = b"rosetta-window-fgs-probe\0";
        let fd = raw_syscall(
            libc::SYS_memfd_create as u64,
            [name.as_ptr() as u64, libc::MFD_CLOEXEC as u64, 0, 0, 0, 0],
        );
        if fd >= 0 {
            if unsafe { libc::ftruncate(fd as i32, 4096) } == 0 {
                let mapped = raw_syscall(
                    libc::SYS_mmap as u64,
                    [
                        host,
                        4096,
                        (libc::PROT_READ | libc::PROT_WRITE) as u64,
                        (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                        fd as u64,
                        0,
                    ],
                );
                if mapped == host as i64 {
                    unsafe { core::ptr::write_volatile(host as *mut u64, 0x1234_5678) };
                    ok = unsafe { core::ptr::read_volatile(host as *const u64) } == 0x1234_5678
                        && guest_memory::unmap_guest(LOGICAL_PAGE, 4096) == 0;
                }
            }
            let _ = raw_syscall(libc::SYS_close as u64, [fd as u64, 0, 0, 0, 0, 0]);
        }
        let message = format!(
            "PRODUCT_WINDOW_{} base={base:#x} logical_limit={limit:#x}",
            if ok { "PASS" } else { "FAIL" }
        );
        let c = CString::new(message).unwrap();
        unsafe { ndk_log::__android_log_write(4, c"RosettaGumNative".as_ptr(), c.as_ptr()) };
    } else {
        unsafe {
            ndk_log::__android_log_write(
                6,
                c"RosettaGumNative".as_ptr(),
                c"PRODUCT_WINDOW_FAIL reservation".as_ptr(),
            )
        };
    }
    unsafe { libc::_exit(if ok { 0 } else { 2 }) };
}
