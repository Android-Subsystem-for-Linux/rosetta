//! 切换尾段与安全点发射：调度慢路径入口与中断检查前缀。

use core::ffi::c_void;
use std::sync::atomic::Ordering;

use super::callouts::on_safe_point;
use crate::binding::{
    CallbackState, EntryLabels, HOST_X18, INTERRUPT_FLAG_PTR, NATIVE_STACK_TOP, SWITCH_PENDING,
};
use crate::cbinding::gum;

/// syscall callout 正常返回后才判断是否切换，避免跳过 Gum 的收尾。
/// 快路径只借用已压栈的 x16/x17；切换路径的客体现场已经交给 sentry。
pub(super) unsafe fn emit_switch_tail(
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

pub(super) unsafe fn emit_safe_point(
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
