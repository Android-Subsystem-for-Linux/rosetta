//! Gum writer 发射:全量访存翻译、字面量/PC 相对装载与 SP 算术。

use core::{ffi::c_void, ptr, sync::atomic::Ordering};

use super::decode::{MemoryPlan, gpr_register};
use crate::binding::fault_sites::{self, FaultKind, FaultSite};
use crate::binding::{BAD_GUEST_ADDRESS, CallbackState, EntryLabels, LOGICAL_SP};
use crate::cbinding::gum;

pub(super) unsafe fn emit_memory_plan(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: MemoryPlan,
    source_pc: u64,
) {
    let logical_base = state.code_logical_base.load(Ordering::Acquire);
    let native_base = state.code_native_base.load(Ordering::Acquire);
    let size = state.code_mapping_size.load(Ordering::Acquire);
    if size < plan.access_bytes {
        emit_unsupported(writer, source_pc, plan.word);
        return;
    }
    let maximum = logical_base + size - plan.access_bytes;
    // 客体可见范围是 [0, 2^k) 预留窗时,越界等价于末字节地址高位非零:
    // 一次右移测试覆盖起点越界与顶边跨界,且全程不触碰客体 NZCV。
    let exact_window = logical_base == 0 && size.is_power_of_two();
    let shift = size.trailing_zeros();
    let mut available = [16u32, 17, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6]
        .into_iter()
        .filter(|reg| plan.used_gprs & (1u32 << reg) == 0);
    let first = available.next().expect("A64 访存缺少临时寄存器");
    let second = available.next().expect("A64 访存缺少第二临时寄存器");
    let first_reg = gum::arm64_reg_ARM64_REG_X0 + first;
    let second_reg = gum::arm64_reg_ARM64_REG_X0 + second;
    let xzr = gum::arm64_reg_ARM64_REG_XZR;
    let labels = Box::new(EntryLabels {
        skip: 0,
        done: 0,
        after: 0,
    });
    let invalid = ptr::addr_of!(labels.skip).cast::<c_void>();
    let valid = ptr::addr_of!(labels.done).cast::<c_void>();
    state
        .entry_labels
        .lock()
        .expect("访存标签表损坏")
        .push(labels);
    unsafe {
        assert_ne!(
            gum::gum_arm64_writer_put_push_reg_reg(writer, first_reg, second_reg),
            0
        );
        if !exact_window {
            gum::gum_arm64_writer_put_mov_reg_nzcv(writer, first_reg);
            assert_ne!(
                gum::gum_arm64_writer_put_push_reg_reg(writer, first_reg, xzr),
                0
            );
        }
    }
    if plan.rn == 31 && plan.base_is_sp {
        let sp = LOGICAL_SP.with(|slot| slot.as_ptr() as u64);
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_ldr_reg_u64(writer, first_reg, sp),
                0
            );
            assert_ne!(
                gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, first_reg, first_reg, 0),
                0
            );
        }
    } else if plan.rn == 31 {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_ldr_reg_u64(writer, first_reg, 0),
                0
            )
        };
    } else {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_mov_reg_reg(writer, first_reg, gpr_register(plan.rn)),
                0
            )
        };
    }
    if plan.access_offset != 0 {
        // 12 位内的偏移直接立即数加减,省一次字面量装载和一次寄存器加。
        let off = plan.access_offset;
        unsafe {
            if (0..=4095).contains(&off) {
                assert_ne!(
                    gum::gum_arm64_writer_put_add_reg_reg_imm(
                        writer,
                        first_reg,
                        first_reg,
                        off as u64
                    ),
                    0
                );
            } else if (-4095..0).contains(&off) {
                assert_ne!(
                    gum::gum_arm64_writer_put_sub_reg_reg_imm(
                        writer,
                        first_reg,
                        first_reg,
                        (-off) as u64
                    ),
                    0
                );
            } else {
                assert_ne!(
                    gum::gum_arm64_writer_put_ldr_reg_u64(
                        writer,
                        second_reg,
                        plan.access_offset as u64
                    ),
                    0
                );
                assert_ne!(
                    gum::gum_arm64_writer_put_add_reg_reg_reg(writer, first_reg, first_reg, second_reg),
                    0
                );
            }
        }
    }
    if let Some((rm, option, shift)) = plan.register_offset {
        if rm != 31 {
            unsafe {
                if option == 2 {
                    assert_ne!(
                        gum::gum_arm64_writer_put_uxtw_reg_reg(
                            writer,
                            second_reg,
                            gum::arm64_reg_ARM64_REG_W0 + rm
                        ),
                        0
                    );
                } else if option == 6 {
                    gum::gum_arm64_writer_put_instruction(writer, 0x9340_7c00 | (rm << 5) | second);
                } else {
                    assert_ne!(
                        gum::gum_arm64_writer_put_mov_reg_reg(writer, second_reg, gpr_register(rm)),
                        0
                    );
                }
                if shift != 0 {
                    assert_ne!(
                        gum::gum_arm64_writer_put_lsl_reg_imm(
                            writer,
                            second_reg,
                            second_reg,
                            shift as u8
                        ),
                        0
                    );
                }
                assert_ne!(
                    gum::gum_arm64_writer_put_add_reg_reg_reg(
                        writer, first_reg, first_reg, second_reg
                    ),
                    0
                );
            }
        }
    }
    if let Some(mask) = plan.align_mask {
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_and_reg_reg_imm(writer, first_reg, first_reg, mask)
            },
            0
        );
    }
    // AArch64 用户态访存忽略指针顶字节；客体基址寄存器本身仍保留标签。
    assert_ne!(
        unsafe {
            gum::gum_arm64_writer_put_and_reg_reg_imm(
                writer,
                first_reg,
                first_reg,
                0x00ff_ffff_ffff_ffff,
            )
        },
        0
    );
    if exact_window {
        unsafe {
            if plan.access_bytes > 1 {
                assert_ne!(
                    gum::gum_arm64_writer_put_add_reg_reg_imm(
                        writer,
                        second_reg,
                        first_reg,
                        (plan.access_bytes - 1) as u64,
                    ),
                    0
                );
                // lsr second, second, #shift
                gum::gum_arm64_writer_put_instruction(
                    writer,
                    0xd340_fc00 | (shift << 16) | (second << 5) | second,
                );
            } else {
                // lsr second, first, #shift
                gum::gum_arm64_writer_put_instruction(
                    writer,
                    0xd340_fc00 | (shift << 16) | (first << 5) | second,
                );
            }
            gum::gum_arm64_writer_put_cbz_reg_label(writer, second_reg, valid);
        }
    } else {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_ldr_reg_u64(writer, second_reg, logical_base),
                0
            );
            assert_ne!(
                gum::gum_arm64_writer_put_cmp_reg_reg(writer, first_reg, second_reg),
                0
            );
            gum::gum_arm64_writer_put_b_cond_label(writer, gum::arm64_cc_ARM64_CC_LO, invalid);
            assert_ne!(
                gum::gum_arm64_writer_put_ldr_reg_u64(writer, second_reg, maximum),
                0
            );
            assert_ne!(
                gum::gum_arm64_writer_put_cmp_reg_reg(writer, first_reg, second_reg),
                0
            );
            gum::gum_arm64_writer_put_b_cond_label(writer, gum::arm64_cc_ARM64_CC_LS, valid);
        }
    }
    unsafe {
        assert_ne!(gum::gum_arm64_writer_put_label(writer, invalid), 0);
        if !exact_window {
            assert_ne!(
                gum::gum_arm64_writer_put_pop_reg_reg(writer, second_reg, xzr),
                0
            );
            gum::gum_arm64_writer_put_mov_nzcv_reg(writer, second_reg);
        }
        let bad_address = BAD_GUEST_ADDRESS.with(|slot| slot.as_ptr() as u64);
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, second_reg, bad_address),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_str_reg_reg_offset(writer, first_reg, second_reg, 0),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, first_reg, second_reg),
            0
        );
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Bounds { write: plan.write },
            },
        );
        gum::gum_arm64_writer_put_brk_imm(writer, 0x436);
        assert_ne!(gum::gum_arm64_writer_put_label(writer, valid), 0);
        if !exact_window {
            assert_ne!(
                gum::gum_arm64_writer_put_pop_reg_reg(writer, second_reg, xzr),
                0
            );
            gum::gum_arm64_writer_put_mov_nzcv_reg(writer, second_reg);
        }
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(
                writer,
                second_reg,
                native_base.wrapping_sub(logical_base)
            ),
            0
        );
        assert_ne!(
            gum::gum_arm64_writer_put_add_reg_reg_reg(writer, first_reg, first_reg, second_reg),
            0
        );
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Memory {
                    scratch_a: first as usize,
                    scratch_b: second as usize,
                    scratch_c: 31,
                    access_bytes: plan.access_bytes,
                    write: plan.write,
                },
            },
        );
        let reg_mask = 31 << plan.base_operand_shift;
        gum::gum_arm64_writer_put_instruction(
            writer,
            (plan.word & !reg_mask) | (first << plan.base_operand_shift),
        );
    }
    if plan.writeback_offset.is_some() || plan.writeback_register.is_some() {
        unsafe {
            if plan.rn == 31 && plan.base_is_sp {
                let sp = LOGICAL_SP.with(|slot| slot.as_ptr() as u64);
                assert_ne!(
                    gum::gum_arm64_writer_put_ldr_reg_u64(writer, first_reg, sp),
                    0
                );
                assert_ne!(
                    gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, first_reg, first_reg, 0),
                    0
                );
            } else {
                assert_ne!(
                    gum::gum_arm64_writer_put_mov_reg_reg(writer, first_reg, gpr_register(plan.rn)),
                    0
                );
            }
            if let Some(displacement) = plan.writeback_offset {
                if displacement != 0 {
                    assert_ne!(
                        gum::gum_arm64_writer_put_ldr_reg_u64(
                            writer,
                            second_reg,
                            displacement as u64
                        ),
                        0
                    );
                    assert_ne!(
                        gum::gum_arm64_writer_put_add_reg_reg_reg(
                            writer, first_reg, first_reg, second_reg
                        ),
                        0
                    );
                }
            } else if let Some(rm) = plan.writeback_register {
                assert_ne!(
                    gum::gum_arm64_writer_put_add_reg_reg_reg(
                        writer,
                        first_reg,
                        first_reg,
                        gpr_register(rm)
                    ),
                    0
                );
            }
            if plan.rn == 31 && plan.base_is_sp {
                let sp = LOGICAL_SP.with(|slot| slot.as_ptr() as u64);
                assert_ne!(
                    gum::gum_arm64_writer_put_ldr_reg_u64(writer, second_reg, sp),
                    0
                );
                assert_ne!(
                    gum::gum_arm64_writer_put_str_reg_reg_offset(writer, first_reg, second_reg, 0),
                    0
                );
            } else {
                assert_ne!(
                    gum::gum_arm64_writer_put_mov_reg_reg(writer, gpr_register(plan.rn), first_reg),
                    0
                );
            }
        }
    }
    unsafe {
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, first_reg, second_reg),
            0
        )
    };
}

pub(super) fn emit_unsupported(writer: *mut gum::GumArm64Writer, source_pc: u64, word: u32) {
    #[cfg(debug_assertions)]
    eprintln!("rosetta: 暂不支持 A64 指令 pc={source_pc:#x} word={word:#010x}");
    unsafe {
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Unsupported,
            },
        );
        gum::gum_arm64_writer_put_brk_imm(writer, 0x437);
    }
}

pub(super) unsafe fn emit_logical_pc_relative(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    word: u32,
    native_pc: u64,
) {
    let rd = word & 31;
    if rd == 31 {
        unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
        return;
    }
    let raw_imm = (((word >> 5) & 0x7ffff) << 2) | ((word >> 29) & 3);
    let signed_imm = ((i64::from(raw_imm) << 43) >> 43) as u64;
    let logical_base = state.code_logical_base.load(Ordering::Acquire);
    let native_base = state.code_native_base.load(Ordering::Acquire);
    let logical_pc = logical_base + (native_pc - native_base);
    let target = if word >> 31 != 0 {
        (logical_pc & !4095).wrapping_add(signed_imm.wrapping_shl(12))
    } else {
        logical_pc.wrapping_add(signed_imm)
    };
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, gpr_register(rd), target) },
        0
    );
}

pub(super) unsafe fn emit_literal_load(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    source_pc: u64,
    word: u32,
) {
    let vector = word & (1 << 26) != 0;
    let opc = (word >> 30) & 3;
    let (instruction, bytes) = match (vector, opc) {
        (false, 0) => (0xb940_0000, 4),
        (false, 1) => (0xf940_0000, 8),
        (false, 2) => (0xb980_0000, 4),
        (true, 0) => (0xbd40_0000, 4),
        (true, 1) => (0xfd40_0000, 8),
        (true, 2) => (0x3dc0_0000, 16),
        (false, 3) => {
            unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
            return;
        }
        _ => {
            emit_unsupported(writer, source_pc, word);
            return;
        }
    };
    let rt = word & 31;
    let mut available = [16u32, 17, 15, 14, 13, 12, 11, 10]
        .into_iter()
        .filter(|reg| vector || *reg != rt);
    let first = available.next().unwrap();
    let second = available.next().unwrap();
    let first_reg = gpr_register(first);
    let second_reg = gpr_register(second);
    let displacement = (i64::from((word >> 5) & 0x7ffff) << 45) >> 43;
    let target = source_pc.wrapping_add(displacement as u64);
    let logical_base = state.code_logical_base.load(Ordering::Acquire);
    let native_base = state.code_native_base.load(Ordering::Acquire);
    let size = state.code_mapping_size.load(Ordering::Acquire);
    let valid = target >= logical_base
        && target
            .checked_add(bytes)
            .is_some_and(|end| end <= logical_base + size);
    unsafe {
        assert_ne!(
            gum::gum_arm64_writer_put_push_reg_reg(writer, first_reg, second_reg),
            0
        );
        if !valid {
            let bad = BAD_GUEST_ADDRESS.with(|slot| slot.as_ptr() as u64);
            assert_ne!(
                gum::gum_arm64_writer_put_ldr_reg_u64(writer, first_reg, bad),
                0
            );
            assert_ne!(
                gum::gum_arm64_writer_put_ldr_reg_u64(writer, second_reg, target),
                0
            );
            assert_ne!(
                gum::gum_arm64_writer_put_str_reg_reg_offset(writer, second_reg, first_reg, 0),
                0
            );
            assert_ne!(
                gum::gum_arm64_writer_put_pop_reg_reg(writer, first_reg, second_reg),
                0
            );
            fault_sites::record(
                (*writer).pc,
                FaultSite {
                    source_pc,
                    kind: FaultKind::Bounds { write: false },
                },
            );
            gum::gum_arm64_writer_put_brk_imm(writer, 0x436);
            return;
        }
        let host = native_base + (target - logical_base);
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, first_reg, host),
            0
        );
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Memory {
                    scratch_a: first as usize,
                    scratch_b: second as usize,
                    scratch_c: 31,
                    access_bytes: bytes,
                    write: false,
                },
            },
        );
        gum::gum_arm64_writer_put_instruction(writer, instruction | (first << 5) | rt);
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, first_reg, second_reg),
            0
        );
    }
}

pub(super) unsafe fn emit_sp_arithmetic(
    writer: *mut gum::GumArm64Writer,
    word: u32,
    sp_read: bool,
    sp_write: bool,
) {
    let rn = (word >> 5) & 31;
    let rd = word & 31;
    // add/sub (extended register) 的另一操作数在 Rm 字段;临时寄存器若与它
    // 相同,替换 Rn 后会把指令变成自比较(如 cmp sp, x16 变成 x16 与自身
    // 比较,标志位恒为相等)。立即数与逻辑立即数形式没有寄存器 Rm。
    let rm = if (word & 0x1f20_0000) == 0x0b20_0000 {
        (word >> 16) & 31
    } else {
        31
    };
    let mut available = [16u32, 17, 15, 14, 13, 12]
        .into_iter()
        .filter(|reg| *reg != rn && *reg != rd && *reg != rm);
    let first = available.next().expect("SP 指令无临时寄存器");
    let second = available.next().expect("SP 指令无第二临时寄存器");
    let first_reg = gum::arm64_reg_ARM64_REG_X0 + first;
    let second_reg = gum::arm64_reg_ARM64_REG_X0 + second;
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_push_reg_reg(writer, first_reg, second_reg) },
        0
    );
    let logical_sp = LOGICAL_SP.with(|slot| slot.as_ptr() as u64);
    if sp_read {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, first_reg, logical_sp) },
            0
        );
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, first_reg, first_reg, 0)
            },
            0
        );
    }
    let mut normalized = word;
    if sp_read {
        normalized = (normalized & !(31 << 5)) | (first << 5);
    }
    if sp_write {
        normalized = (normalized & !31) | first;
    }
    unsafe { gum::gum_arm64_writer_put_instruction(writer, normalized) };
    if sp_write {
        assert_ne!(
            unsafe { gum::gum_arm64_writer_put_ldr_reg_u64(writer, second_reg, logical_sp) },
            0
        );
        assert_ne!(
            unsafe {
                gum::gum_arm64_writer_put_str_reg_reg_offset(writer, first_reg, second_reg, 0)
            },
            0
        );
    }
    assert_ne!(
        unsafe { gum::gum_arm64_writer_put_pop_reg_reg(writer, first_reg, second_reg) },
        0
    );
}
