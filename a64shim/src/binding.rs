//! Gum 的类型和函数来自 bindgen；本层只处理所有权与回调时序。

use core::{ffi::c_void, ptr::NonNull};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crate::cbinding::gum;

thread_local! {
    // Rust's thread-local storage uses the host bionic TLS. Guest TPIDR_EL0
    // is never installed into the real hardware register.
    static GUEST_TLS: Cell<u64> = const { Cell::new(0) };
    static EXIT_STACK: Cell<u64> = const { Cell::new(0) };
    static PENDING_RESUME: Cell<ResumePending> = const { Cell::new(ResumePending { pc: 0, x17: 0, active: false }) };
}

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

pub type RosettaSyscallHandler =
    Option<unsafe extern "C" fn(*mut RosettaSyscallFrame, *mut c_void)>;

struct CallbackState {
    handler: unsafe extern "C" fn(*mut RosettaSyscallFrame, *mut c_void),
    user: *mut c_void,
    code: RwLock<Vec<CodeRange>>,
    compiled: Mutex<BTreeMap<u64, BTreeMap<u64, u64>>>,
    exit_target: AtomicU64,
    guest_lo: AtomicU64,
    guest_hi: AtomicU64,
}

#[derive(Clone, Copy)]
struct CodeRange {
    start: u64,
    end: u64,
}

impl CallbackState {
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
const LDAR_XR_FROM_XR: u32 = 0xc8df_fc00;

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
    let mut frame = RosettaSyscallFrame {
        pc: site.source_pc,
        sp: cpu.sp,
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
    cpu.sp = frame.sp;
    cpu.nzcv = frame.nzcv;
    cpu.x.copy_from_slice(&frame.x[..29]);
    cpu.fp = frame.x[29];
    cpu.lr = frame.x[30];
    for (dst, src) in cpu.v.iter_mut().zip(frame.v.iter()) {
        dst.q = *src;
    }
}

unsafe extern "C" fn transform(
    iterator: *mut gum::GumStalkerIterator,
    output: *mut gum::GumStalkerOutput,
    data: *mut c_void,
) {
    let state = unsafe { &*data.cast::<CallbackState>() };
    let code = state.code.read().expect("guest code registry poisoned");
    let guest_lo = state.guest_lo.load(Ordering::Acquire);
    let guest_hi = state.guest_hi.load(Ordering::Acquire);
    let mut insn: *const gum::cs_insn = core::ptr::null();
    let mut first = true;
    let mut block_start = None;
    let mut block_end = 0;
    let mut previous_guest = false;
    loop {
        if previous_guest && (block_end & 4095) == 0 && !CallbackState::contains(&code, block_end) {
            // Gum reads the next source instruction in iterator_next(). End
            // this block before it speculatively touches an unregistered page.
            break;
        }
        if unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } == 0 {
            break;
        }
        // AArch64 SVC: fixed bits 0xd4000001, immediate in bits 5..20.
        let instruction = unsafe { &*insn };
        let word = u32::from_le_bytes(instruction.bytes[..4].try_into().expect("A64 instruction"));
        let guest = CallbackState::contains(&code, instruction.address);
        previous_guest = guest;
        if first {
            block_start = Some(instruction.address);
        }
        block_end = instruction.address + u64::from(instruction.size);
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
        first = false;
        if guest && instruction.size == 4 && (word & !0x001f_ffe0) == 0xd400_0001 {
            let site = Box::new(SyscallSite {
                state: data.cast::<CallbackState>(),
                source_pc: instruction.address,
            });
            unsafe {
                gum::gum_stalker_iterator_put_callout(
                    iterator,
                    Some(on_syscall),
                    Box::into_raw(site).cast(),
                    Some(destroy_site),
                );
            }
            let target = state.exit_target.load(Ordering::Acquire);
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
                // LDAR xRt, [xRt] reads the Rust AtomicU64 with acquire
                // ordering and writes only the guest destination register.
                unsafe {
                    gum::gum_arm64_writer_put_instruction(
                        writer,
                        LDAR_XR_FROM_XR | (target << 5) | target,
                    )
                };
            }
        } else if guest && (word & MASK_TPIDR) == MSR_TPIDR_EL0 {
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
        } else if !guest && guest_lo <= instruction.address && instruction.address < guest_hi {
            // An unregistered address in guest VA must not execute raw SVC or
            // write bionic TPIDR_EL0. The fault path will classify this trap.
            let writer = unsafe { (*output).writer.arm64 };
            unsafe { gum::gum_arm64_writer_put_instruction(writer, 0) };
        } else {
            unsafe { gum::gum_stalker_iterator_keep(iterator) };
        }
    }
    if let Some(start) = block_start {
        if CallbackState::contains(&code, start) {
            state
                .compiled
                .lock()
                .expect("guest block registry poisoned")
                .entry(current_tid())
                .or_default()
                .insert(start, block_end);
        }
    }
}

impl Stalker {
    fn invalidation_targets(&self, start: u64, end: u64) -> Vec<(u64, u64)> {
        let mut compiled = self
            ._state
            .compiled
            .lock()
            .expect("guest block registry poisoned");
        let mut targets = Vec::new();
        for (tid, blocks) in compiled.iter_mut() {
            blocks.retain(|pc, block_end| {
                if *pc < end && *block_end > start {
                    targets.push((*tid, *pc));
                    false
                } else {
                    true
                }
            });
        }
        targets
    }

    fn invalidate_targets(&self, targets: Vec<(u64, u64)>) {
        for (tid, pc) in targets {
            unsafe {
                gum::gum_stalker_invalidate_for_thread(self.gum.as_ptr(), tid, pc as *const c_void)
            };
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
            code: RwLock::new(Vec::new()),
            compiled: Mutex::new(BTreeMap::new()),
            exit_target: AtomicU64::new(0),
            guest_lo: AtomicU64::new(0),
            guest_hi: AtomicU64::new(0),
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

    pub fn follow_current(&self) -> bool {
        let tid = current_tid();
        if tid == 0 || EXIT_STACK.with(Cell::get) & 15 != 0 {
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
        let mut ranges = self
            ._state
            .code
            .write()
            .expect("guest code registry poisoned");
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
        *ranges = merged;
        true
    }

    pub fn unregister_code(&self, start: u64, len: u64) -> bool {
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        if len == 0 || start & 3 != 0 || end & 3 != 0 {
            return false;
        }
        let mut ranges = self
            ._state
            .code
            .write()
            .expect("guest code registry poisoned");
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
        *ranges = remaining;
        let targets = self.invalidation_targets(start, end);
        drop(ranges);
        self.invalidate_targets(targets);
        true
    }

    pub fn invalidate_code(&self, start: u64, len: u64) -> bool {
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        if len == 0 || start & 3 != 0 || end & 3 != 0 {
            return false;
        }
        // Exclude an in-flight transform until its block extent is recorded.
        let code = self
            ._state
            .code
            .write()
            .expect("guest code registry poisoned");
        let targets = self.invalidation_targets(start, end);
        drop(code);
        self.invalidate_targets(targets);
        true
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

    pub fn set_exit_target(&self, target: u64) -> bool {
        if target & 3 != 0 || self.started.load(Ordering::Acquire) {
            return false;
        }
        self._state.exit_target.store(target, Ordering::Release);
        true
    }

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
