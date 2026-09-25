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
    while unsafe { gum::gum_stalker_iterator_next(iterator, &mut insn) } != 0 {
        // AArch64 SVC: fixed bits 0xd4000001, immediate in bits 5..20.
        let instruction = unsafe { &*insn };
        let word = u32::from_le_bytes(instruction.bytes[..4].try_into().expect("A64 instruction"));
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
                unsafe { gum::gum_arm64_writer_put_branch_address(writer, target) };
            }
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
