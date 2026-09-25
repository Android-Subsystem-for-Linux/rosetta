//! Gum 的类型和函数来自 bindgen；本层只处理所有权与回调时序。

use core::{ffi::c_void, ptr::NonNull};
use std::sync::{
    RwLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use crate::cbinding::gum;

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
    exit_target: AtomicU64,
    exit_stack: AtomicU64,
    pending_pc: AtomicU64,
    pending_x17: AtomicU64,
    pending_restore: AtomicBool,
    virtual_tls: AtomicU64,
}

#[derive(Clone, Copy)]
struct CodeRange {
    start: u64,
    end: u64,
}

impl CallbackState {
    fn is_guest_code(&self, pc: u64) -> bool {
        let ranges = self.code.read().expect("guest code registry poisoned");
        let i = ranges.partition_point(|r| r.start <= pc);
        i > 0 && pc < ranges[i - 1].end
    }
}

struct SyscallSite {
    state: *const CallbackState,
    source_pc: u64,
}

struct RestoreSite {
    state: *const CallbackState,
    source_pc: u64,
}

struct TlsWriteSite {
    state: *const CallbackState,
    source_register: u32,
}

const MASK_TPIDR: u32 = 0xffff_ffe0;
const MRS_TPIDR_EL0: u32 = 0xd53b_d040;
const MSR_TPIDR_EL0: u32 = 0xd51b_d040;
const MRS_TPIDRRO_EL0: u32 = 0xd53b_d060;
const ARM64_NOP: u32 = 0xd503_201f;
const LDAR_XR_FROM_XR: u32 = 0xc8df_fc00;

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
}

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
    let state = unsafe { &*site.state };
    let cpu = unsafe { &*context };
    let value = match site.source_register {
        0..=28 => cpu.x[site.source_register as usize],
        29 => cpu.fp,
        30 => cpu.lr,
        31 => 0,
        _ => unreachable!(),
    };
    state.virtual_tls.store(value, Ordering::Release);
}

unsafe extern "C" fn restore_x17(context: *mut gum::GumCpuContext, data: *mut c_void) {
    let site = unsafe { &*data.cast::<RestoreSite>() };
    let state = unsafe { &*site.state };
    if state.pending_pc.load(Ordering::Acquire) == site.source_pc
        && state.pending_restore.swap(false, Ordering::AcqRel)
    {
        unsafe { (*context).x[17] = state.pending_x17.load(Ordering::Acquire) };
    }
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
    let mut insn: *const gum::cs_insn = core::ptr::null();
    let mut first = true;
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        // AArch64 SVC: fixed bits 0xd4000001, immediate in bits 5..20.
        let instruction = unsafe { &*insn };
        let word = u32::from_le_bytes(instruction.bytes[..4].try_into().expect("A64 instruction"));
        if first && state.is_guest_code(instruction.address) {
            let site = Box::new(RestoreSite {
                state: data.cast(),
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
        if state.is_guest_code(instruction.address)
            && instruction.size == 4
            && (word & !0x001f_ffe0) == 0xd400_0001
        {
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
                let stack_top = state.exit_stack.load(Ordering::Acquire);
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
        } else if state.is_guest_code(instruction.address)
            && ((word & MASK_TPIDR) == MRS_TPIDR_EL0 || (word & MASK_TPIDR) == MRS_TPIDRRO_EL0)
        {
            let target = word & 31;
            let writer = unsafe { (*output).writer.arm64 };
            if target == 31 {
                unsafe { gum::gum_arm64_writer_put_instruction(writer, ARM64_NOP) };
            } else {
                let reg = gum_register(target);
                let address = core::ptr::addr_of!(state.virtual_tls) as u64;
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
        } else if state.is_guest_code(instruction.address) && (word & MASK_TPIDR) == MSR_TPIDR_EL0 {
            let site = Box::new(TlsWriteSite {
                state: data.cast(),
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
        } else {
            unsafe { gum::gum_stalker_iterator_keep(iterator) };
        }
    }
}

impl Stalker {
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
            exit_target: AtomicU64::new(0),
            exit_stack: AtomicU64::new(0),
            pending_pc: AtomicU64::new(0),
            pending_x17: AtomicU64::new(0),
            pending_restore: AtomicBool::new(false),
            virtual_tls: AtomicU64::new(0),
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
        })
    }

    pub fn follow_current(&self) {
        self.started.store(true, Ordering::Release);
        unsafe {
            gum::gum_stalker_follow_me(
                self.gum.as_ptr(),
                self.transformer.as_ptr(),
                core::ptr::null_mut(),
            )
        };
    }

    pub fn unfollow_current(&self) {
        unsafe { gum::gum_stalker_unfollow_me(self.gum.as_ptr()) };
    }

    pub fn deactivate_current(&self) {
        unsafe { gum::gum_stalker_deactivate(self.gum.as_ptr()) };
    }

    pub fn activate_current(&self, target: u64) {
        unsafe { gum::gum_stalker_activate(self.gum.as_ptr(), target as *const c_void) };
    }

    pub fn prepare_resume(&self, target: u64, x17: u64) -> bool {
        if target & 3 != 0 {
            return false;
        }
        self._state.pending_x17.store(x17, Ordering::Release);
        self._state.pending_pc.store(target, Ordering::Release);
        self._state.pending_restore.store(true, Ordering::Release);
        true
    }

    pub fn set_guest_tls(&self, value: u64) {
        self._state.virtual_tls.store(value, Ordering::Release);
    }

    pub fn guest_tls(&self) -> u64 {
        self._state.virtual_tls.load(Ordering::Acquire)
    }

    pub fn register_code(&self, start: u64, len: u64) -> bool {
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

    pub fn set_exit_target(&self, target: u64) -> bool {
        if target & 3 != 0 || self.started.load(Ordering::Acquire) {
            return false;
        }
        self._state.exit_target.store(target, Ordering::Release);
        true
    }

    pub fn set_exit_stack(&self, stack_top: u64) -> bool {
        if stack_top & 15 != 0 || self.started.load(Ordering::Acquire) {
            return false;
        }
        self._state.exit_stack.store(stack_top, Ordering::Release);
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
