//! Gum callout 本体：syscall、安全点、TLS 写与探针恢复点。

use core::ffi::c_void;
use std::cell::Cell;

use super::{SyscallSite, TlsWriteSite};
#[cfg(feature = "probe")]
use super::RestoreSite;
use crate::binding::{CallbackState, GUEST_TLS, LOGICAL_SP, RosettaSyscallFrame};
#[cfg(feature = "probe")]
use crate::binding::{PENDING_RESUME, ResumePending};
use crate::cbinding::gum;

pub(super) unsafe extern "C" fn destroy_site(data: *mut c_void) {
    if !data.is_null() {
        // SAFETY: The transformer allocates this site once and transfers it to Gum.
        drop(unsafe { Box::from_raw(data.cast::<SyscallSite>()) });
    }
}

#[cfg(feature = "probe")]
pub(super) unsafe extern "C" fn destroy_restore_site(data: *mut c_void) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(data.cast::<RestoreSite>()) });
    }
}

pub(super) unsafe extern "C" fn destroy_tls_write_site(data: *mut c_void) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(data.cast::<TlsWriteSite>()) });
    }
}

pub(super) unsafe extern "C" fn write_guest_tls(
    context: *mut gum::GumCpuContext,
    data: *mut c_void,
) {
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

#[cfg(feature = "probe")]
pub(super) unsafe extern "C" fn interrupt_probe_hit(
    _context: *mut gum::GumCpuContext,
    _data: *mut c_void,
) {
    let marker = b"unexpected: live-loop invalidation reached callout\n";
    unsafe { libc::write(2, marker.as_ptr().cast(), marker.len()) };
    unsafe { libc::_exit(2) };
}

#[cfg(feature = "probe")]
pub(super) unsafe extern "C" fn restore_x17(context: *mut gum::GumCpuContext, data: *mut c_void) {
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

pub(super) unsafe extern "C" fn on_syscall(context: *mut gum::GumCpuContext, data: *mut c_void) {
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
    #[cfg(feature = "probe")]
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

pub(super) unsafe extern "C" fn on_safe_point(cpu: *mut gum::GumCpuContext, data: *mut c_void) {
    let state = unsafe { &*data.cast::<CallbackState>() };
    if let Some(handler) = state.safe_point_handler.get() {
        unsafe { handler(cpu, state.user) };
    }
}
