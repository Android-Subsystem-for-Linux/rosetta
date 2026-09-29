//! 客体块入口发射：完整现场恢复与条件入口前缀。

use core::{ffi::c_void, mem::offset_of};
use std::cell::Cell;

use super::gum_register;
use crate::binding::{CallbackState, ENTRY_FRAME, ENTRY_PENDING, EntryFrame, EntryLabels};
use crate::cbinding::gum;

/// 在 Stalker 已跟踪的目标块入口恢复客体寄存器。硬件 SP 始终保留原生栈。
pub unsafe fn emit_full_entry(writer: *mut gum::GumArm64Writer, frame: *const EntryFrame) {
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

pub(super) unsafe fn emit_conditional_entry(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
) {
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
