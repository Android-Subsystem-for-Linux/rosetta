//! ARM64 客体逻辑地址到执行进程地址的指令级转换。

use core::{arch::asm, ffi::c_void, ptr, sync::atomic::Ordering};

use super::fault_sites::{self, FaultKind, FaultSite};
use super::{BAD_GUEST_ADDRESS, CallbackState, EntryLabels, LOGICAL_SP};
use crate::cbinding::gum;

struct MemoryPlan {
    word: u32,
    rn: u32,
    base_operand_shift: u32,
    base_is_sp: bool,
    used_gprs: u32,
    access_offset: i64,
    register_offset: Option<(u32, u32, u32)>,
    align_mask: Option<u64>,
    writeback_offset: Option<i64>,
    writeback_register: Option<u32>,
    post_index: bool,
    access_bytes: u64,
    write: bool,
}

fn unsigned_integer_plan(word: u32) -> MemoryPlan {
    let rn = (word >> 5) & 31;
    let rt = word & 31;
    let access_bytes = 1u64 << ((word >> 30) & 3);
    let offset = i64::from((word >> 10) & 4095) * access_bytes as i64;
    MemoryPlan {
        word: word & !(0xfff << 10),
        rn,
        base_operand_shift: 5,
        base_is_sp: true,
        used_gprs: (1u32 << rn) | (1u32 << rt),
        access_offset: offset,
        register_offset: None,
        align_mask: None,
        writeback_offset: None,
        writeback_register: None,
        post_index: false,
        access_bytes,
        write: (word >> 22) & 3 == 0,
    }
}

fn unsigned_vector_plan(word: u32) -> MemoryPlan {
    let rn = (word >> 5) & 31;
    let opc = (word >> 22) & 3;
    let access_bytes = if opc & 2 != 0 {
        16
    } else {
        1u64 << ((word >> 30) & 3)
    };
    MemoryPlan {
        word: word & !(0xfff << 10),
        rn,
        base_operand_shift: 5,
        base_is_sp: true,
        used_gprs: 1u32 << rn,
        access_offset: i64::from((word >> 10) & 4095) * access_bytes as i64,
        register_offset: None,
        align_mask: None,
        writeback_offset: None,
        writeback_register: None,
        post_index: false,
        access_bytes,
        write: opc & 1 == 0,
    }
}

fn signed_integer_plan(word: u32) -> Option<MemoryPlan> {
    if (word & 0x3b20_0000) != 0x3800_0000 {
        return None;
    }
    let rn = (word >> 5) & 31;
    let rt = word & 31;
    let mode = (word >> 10) & 3;
    let vector = word & (1 << 26) != 0;
    let opc = (word >> 22) & 3;
    let access_bytes = if vector && opc & 2 != 0 {
        16
    } else {
        1u64 << ((word >> 30) & 3)
    };
    let raw_imm = ((word >> 12) & 511) as i64;
    let displacement = (raw_imm << 55) >> 55;
    let writeback = mode == 1 || mode == 3;
    if writeback && !vector && rn == rt && rn != 31 {
        return None;
    }
    let normalized_mode = if mode == 2 { 2 } else { 0 };
    Some(MemoryPlan {
        word: (word & !((511 << 12) | (3 << 10))) | (normalized_mode << 10),
        rn,
        base_operand_shift: 5,
        base_is_sp: true,
        used_gprs: (1u32 << rn) | if vector { 0 } else { 1u32 << rt },
        access_offset: if mode == 1 { 0 } else { displacement },
        register_offset: None,
        align_mask: None,
        writeback_offset: writeback.then_some(displacement),
        writeback_register: None,
        post_index: mode == 1,
        access_bytes,
        write: if vector { opc & 1 == 0 } else { opc == 0 },
    })
}

fn is_pair_instruction(id: u32) -> bool {
    matches!(
        id,
        gum::arm64_insn_ARM64_INS_LDP
            | gum::arm64_insn_ARM64_INS_STP
            | gum::arm64_insn_ARM64_INS_LDNP
            | gum::arm64_insn_ARM64_INS_STNP
            | gum::arm64_insn_ARM64_INS_LDPSW
    )
}

fn pair_plan(word: u32, id: u32) -> Option<MemoryPlan> {
    if !is_pair_instruction(id) {
        return None;
    }
    let vector = (word >> 26) & 1 != 0;
    let opc = (word >> 30) & 3;
    let element_bytes = if vector {
        if opc == 3 {
            return None;
        }
        4u64 << opc
    } else {
        match opc {
            0 | 1 => 4,
            2 => 8,
            _ => return None,
        }
    };
    let rn = (word >> 5) & 31;
    let rt = word & 31;
    let rt2 = (word >> 10) & 31;
    let mode = (word >> 23) & 3;
    let signed_imm = (((word >> 15) & 127) as i64) << 57 >> 57;
    let displacement = signed_imm * element_bytes as i64;
    let writeback = mode == 1 || mode == 3;
    if writeback && !vector && rn != 31 && (rn == rt || rn == rt2) {
        return None;
    }
    let mut used_gprs = 1u32 << rn;
    if !vector {
        used_gprs |= (1u32 << rt) | (1u32 << rt2);
    }
    let normalized_mode = if mode == 0 { 0 } else { 2 };
    Some(MemoryPlan {
        word: (word & !((127 << 15) | (3 << 23))) | (normalized_mode << 23),
        rn,
        base_operand_shift: 5,
        base_is_sp: true,
        used_gprs,
        access_offset: if mode == 1 { 0 } else { displacement },
        register_offset: None,
        align_mask: None,
        writeback_offset: writeback.then_some(displacement),
        writeback_register: None,
        post_index: mode == 1,
        access_bytes: element_bytes * 2,
        write: (word >> 22) & 1 == 0,
    })
}

fn gpr_bit(reg: gum::arm64_reg) -> u32 {
    let x0 = gum::arm64_reg_ARM64_REG_X0;
    let w0 = gum::arm64_reg_ARM64_REG_W0;
    if (x0..=x0 + 28).contains(&reg) {
        1u32 << (reg - x0)
    } else if (w0..=w0 + 30).contains(&reg) {
        1u32 << (reg - w0)
    } else if reg == gum::arm64_reg_ARM64_REG_FP {
        1u32 << 29
    } else if reg == gum::arm64_reg_ARM64_REG_LR {
        1u32 << 30
    } else {
        0
    }
}

fn gpr_register(index: u32) -> gum::arm64_reg {
    match index {
        0..=28 => gum::arm64_reg_ARM64_REG_X0 + index,
        29 => gum::arm64_reg_ARM64_REG_FP,
        30 => gum::arm64_reg_ARM64_REG_LR,
        _ => unreachable!("A64 XZR 不能作为通用寄存器源"),
    }
}

fn atomic_plan(instruction: &gum::cs_insn, word: u32) -> Option<MemoryPlan> {
    let exclusive = (word & 0x3f00_0000) == 0x0800_0000;
    let lse = (word & 0x3b20_0000) == 0x3820_0000;
    if !exclusive && !lse || instruction.detail.is_null() {
        return None;
    }
    let arm64 = unsafe { &(*instruction.detail).__bindgen_anon_1.arm64 };
    if arm64.writeback {
        return None;
    }
    let rn = (word >> 5) & 31;
    let expected_base = if rn == 31 {
        gum::arm64_reg_ARM64_REG_SP
    } else {
        gpr_register(rn)
    };
    let mut used_gprs = 1u32 << rn;
    let mut found_mem = false;
    for operand in &arm64.operands[..usize::from(arm64.op_count).min(arm64.operands.len())] {
        if operand.type_ == gum::arm64_op_type_ARM64_OP_REG {
            used_gprs |= gpr_bit(unsafe { operand.__bindgen_anon_1.reg });
        } else if operand.type_ == gum::arm64_op_type_ARM64_OP_MEM {
            let mem = unsafe { operand.__bindgen_anon_1.mem };
            if found_mem
                || mem.base != expected_base
                || mem.index != gum::arm64_reg_ARM64_REG_INVALID
                || mem.disp != 0
            {
                return None;
            }
            found_mem = true;
        }
    }
    if !found_mem {
        return None;
    }
    let detail = unsafe { &*instruction.detail };
    for reg in &detail.regs_read[..usize::from(detail.regs_read_count).min(detail.regs_read.len())]
    {
        used_gprs |= gpr_bit(u32::from(*reg));
    }
    for reg in
        &detail.regs_write[..usize::from(detail.regs_write_count).min(detail.regs_write.len())]
    {
        used_gprs |= gpr_bit(u32::from(*reg));
    }
    let pair = matches!(
        instruction.id,
        gum::arm64_insn_ARM64_INS_LDXP
            | gum::arm64_insn_ARM64_INS_LDAXP
            | gum::arm64_insn_ARM64_INS_STXP
            | gum::arm64_insn_ARM64_INS_STLXP
            | gum::arm64_insn_ARM64_INS_CASP
            | gum::arm64_insn_ARM64_INS_CASPA
            | gum::arm64_insn_ARM64_INS_CASPL
            | gum::arm64_insn_ARM64_INS_CASPAL
    );
    let access_bytes = (1u64 << ((word >> 30) & 3)) * if pair { 2 } else { 1 };
    Some(MemoryPlan {
        word,
        rn,
        base_operand_shift: 5,
        base_is_sp: true,
        used_gprs,
        access_offset: 0,
        register_offset: None,
        align_mask: None,
        writeback_offset: None,
        writeback_register: None,
        post_index: false,
        access_bytes,
        write: lse || (word & (1 << 22)) == 0,
    })
}

fn dc_zva_plan(word: u32) -> Option<MemoryPlan> {
    if word & !31 != 0xd50b_7420 {
        return None;
    }
    let dczid: u64;
    unsafe { asm!("mrs {value}, dczid_el0", value = out(reg) dczid) };
    if dczid & (1 << 4) != 0 {
        return None;
    }
    let access_bytes = 4u64 << (dczid & 15);
    let rn = word & 31;
    Some(MemoryPlan {
        word,
        rn,
        base_operand_shift: 0,
        base_is_sp: false,
        used_gprs: 1u32 << rn,
        access_offset: 0,
        register_offset: None,
        align_mask: Some(!(access_bytes - 1)),
        writeback_offset: None,
        writeback_register: None,
        post_index: false,
        access_bytes,
        write: true,
    })
}

fn register_offset_plan(word: u32) -> Option<MemoryPlan> {
    if word & 0x3b20_0c00 != 0x3820_0800 {
        return None;
    }
    let option = (word >> 13) & 7;
    if !matches!(option, 2 | 3 | 6 | 7) {
        return None;
    }
    let vector = word & (1 << 26) != 0;
    let opc = (word >> 22) & 3;
    let access_bytes = if vector && opc & 2 != 0 {
        16
    } else {
        1u64 << ((word >> 30) & 3)
    };
    let rn = (word >> 5) & 31;
    let rm = (word >> 16) & 31;
    let rt = word & 31;
    let mut used_gprs = (1u32 << rn) | (1u32 << rm);
    if !vector {
        used_gprs |= 1u32 << rt;
    }
    Some(MemoryPlan {
        word: (word & 0xc4c0_001f) | 0x3900_0000,
        rn,
        base_operand_shift: 5,
        base_is_sp: true,
        used_gprs,
        access_offset: 0,
        register_offset: Some((
            rm,
            option,
            if word & (1 << 12) != 0 {
                access_bytes.trailing_zeros()
            } else {
                0
            },
        )),
        align_mask: None,
        writeback_offset: None,
        writeback_register: None,
        post_index: false,
        access_bytes,
        write: if vector { opc & 1 == 0 } else { opc == 0 },
    })
}

fn structure_vector_plan(instruction: &gum::cs_insn, word: u32) -> Option<MemoryPlan> {
    if word & 0x3f00_0000 != 0x0c00_0000
        || !matches!(
            instruction.id,
            gum::arm64_insn_ARM64_INS_LD1
                | gum::arm64_insn_ARM64_INS_ST1
                | gum::arm64_insn_ARM64_INS_LD2
                | gum::arm64_insn_ARM64_INS_ST2
                | gum::arm64_insn_ARM64_INS_LD3
                | gum::arm64_insn_ARM64_INS_ST3
                | gum::arm64_insn_ARM64_INS_LD4
                | gum::arm64_insn_ARM64_INS_ST4
        )
        || instruction.detail.is_null()
    {
        return None;
    }
    let arm64 = unsafe { &(*instruction.detail).__bindgen_anon_1.arm64 };
    let post_index = word & (1 << 23) != 0;
    let op_count = usize::from(arm64.op_count);
    let vector_count = op_count.checked_sub(if post_index { 2 } else { 1 })?;
    if arm64.writeback != post_index
        || !(1..=4).contains(&vector_count)
        || op_count > arm64.operands.len()
        || arm64.operands[..vector_count]
            .iter()
            .any(|operand| operand.type_ != gum::arm64_op_type_ARM64_OP_REG)
        || arm64.operands[vector_count].type_ != gum::arm64_op_type_ARM64_OP_MEM
    {
        return None;
    }
    let expected_vectors = match instruction.id {
        gum::arm64_insn_ARM64_INS_LD2 | gum::arm64_insn_ARM64_INS_ST2 => 2,
        gum::arm64_insn_ARM64_INS_LD3 | gum::arm64_insn_ARM64_INS_ST3 => 3,
        gum::arm64_insn_ARM64_INS_LD4 | gum::arm64_insn_ARM64_INS_ST4 => 4,
        _ => vector_count,
    };
    if vector_count != expected_vectors {
        return None;
    }
    let rn = (word >> 5) & 31;
    let mem = unsafe { arm64.operands[vector_count].__bindgen_anon_1.mem };
    let expected = if rn == 31 {
        gum::arm64_reg_ARM64_REG_SP
    } else {
        gpr_register(rn)
    };
    if mem.base != expected || mem.index != gum::arm64_reg_ARM64_REG_INVALID || mem.disp != 0 {
        return None;
    }
    let access_bytes = (if word & (1 << 30) != 0 { 16 } else { 8 }) * vector_count as u64;
    let rm = (word >> 16) & 31;
    if post_index {
        let trailing = &arm64.operands[vector_count + 1];
        if rm == 31 {
            if trailing.type_ != gum::arm64_op_type_ARM64_OP_IMM
                || unsafe { trailing.__bindgen_anon_1.imm } != access_bytes as i64
            {
                return None;
            }
        } else if trailing.type_ != gum::arm64_op_type_ARM64_OP_REG
            || unsafe { trailing.__bindgen_anon_1.reg } != gpr_register(rm)
        {
            return None;
        }
    }
    Some(MemoryPlan {
        word: if post_index {
            word & !((1 << 23) | (31 << 16))
        } else {
            word
        },
        rn,
        base_operand_shift: 5,
        base_is_sp: true,
        used_gprs: (1u32 << rn) | if post_index { 1u32 << rm } else { 0 },
        access_offset: 0,
        register_offset: None,
        align_mask: None,
        writeback_offset: if post_index && rm == 31 {
            Some(access_bytes as i64)
        } else {
            None
        },
        writeback_register: if post_index && rm != 31 {
            Some(rm)
        } else {
            None
        },
        post_index,
        access_bytes,
        write: word & (1 << 22) == 0,
    })
}

unsafe fn emit_memory_plan(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: MemoryPlan,
    source_pc: u64,
) {
    let mut available = [16u32, 17, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6]
        .into_iter()
        .filter(|reg| plan.used_gprs & (1u32 << reg) == 0);
    let first = available.next().expect("A64 访存缺少临时寄存器");
    let second = available.next().expect("A64 访存缺少第二临时寄存器");
    let first_reg = gum::arm64_reg_ARM64_REG_X0 + first;
    let second_reg = gum::arm64_reg_ARM64_REG_X0 + second;
    let xzr = gum::arm64_reg_ARM64_REG_XZR;
    let logical_base = state.code_logical_base.load(Ordering::Acquire);
    let native_base = state.code_native_base.load(Ordering::Acquire);
    let size = state.code_mapping_size.load(Ordering::Acquire);
    if size < plan.access_bytes {
        emit_unsupported(writer, source_pc, plan.word);
        return;
    }
    let maximum = logical_base + size - plan.access_bytes;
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
        gum::gum_arm64_writer_put_mov_reg_nzcv(writer, first_reg);
        assert_ne!(
            gum::gum_arm64_writer_put_push_reg_reg(writer, first_reg, xzr),
            0
        );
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
        unsafe {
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
        assert_ne!(gum::gum_arm64_writer_put_label(writer, invalid), 0);
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, second_reg, xzr),
            0
        );
        gum::gum_arm64_writer_put_mov_nzcv_reg(writer, second_reg);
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
        assert_ne!(
            gum::gum_arm64_writer_put_pop_reg_reg(writer, second_reg, xzr),
            0
        );
        gum::gum_arm64_writer_put_mov_nzcv_reg(writer, second_reg);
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
            assert_ne!(
                gum::gum_arm64_writer_put_sub_reg_reg_reg(writer, first_reg, first_reg, second_reg),
                0
            );
            if plan.post_index {
                if let Some(writeback_offset) = plan.writeback_offset {
                    if writeback_offset != 0 {
                        assert_ne!(
                            gum::gum_arm64_writer_put_ldr_reg_u64(
                                writer,
                                second_reg,
                                writeback_offset as u64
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

fn emit_unsupported(writer: *mut gum::GumArm64Writer, source_pc: u64, word: u32) {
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

unsafe fn emit_logical_pc_relative(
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

fn has_unhandled_memory_operand(instruction: &gum::cs_insn, word: u32) -> bool {
    if (word & 0x3b00_0000) == 0x1800_0000 {
        return true; // PC 相对的字面量访存没有通用基址寄存器。
    }
    let mnemonic = &instruction.mnemonic;
    if (mnemonic[0] == b'd' && mnemonic[1] == b'c')
        || (mnemonic[0] == b'i' && mnemonic[1] == b'c')
        || (mnemonic[0] == b's' && mnemonic[1] == b'y' && mnemonic[2] == b's')
    {
        return true; // 缓存和 SYS 指令可能隐式使用逻辑地址。
    }
    if instruction.detail.is_null() {
        return false;
    }
    let arm64 = unsafe { &(*instruction.detail).__bindgen_anon_1.arm64 };
    arm64.operands[..usize::from(arm64.op_count).min(arm64.operands.len())]
        .iter()
        .any(|operand| operand.type_ == gum::arm64_op_type_ARM64_OP_MEM)
}

fn has_sp_operand(instruction: &gum::cs_insn) -> bool {
    if instruction.detail.is_null() {
        return false;
    }
    let arm64 = unsafe { &(*instruction.detail).__bindgen_anon_1.arm64 };
    arm64.operands[..usize::from(arm64.op_count).min(arm64.operands.len())]
        .iter()
        .any(|operand| {
            if operand.type_ != gum::arm64_op_type_ARM64_OP_REG {
                return false;
            }
            let reg = unsafe { operand.__bindgen_anon_1.reg };
            reg == gum::arm64_reg_ARM64_REG_SP || reg == gum::arm64_reg_ARM64_REG_WSP
        })
}

fn sp_operand_roles(instruction: &gum::cs_insn) -> (bool, bool) {
    if instruction.detail.is_null() {
        return (false, false);
    }
    let arm64 = unsafe { &(*instruction.detail).__bindgen_anon_1.arm64 };
    let mut read = false;
    let mut write = false;
    for (index, operand) in arm64.operands[..usize::from(arm64.op_count).min(arm64.operands.len())]
        .iter()
        .enumerate()
    {
        if operand.type_ != gum::arm64_op_type_ARM64_OP_REG {
            continue;
        }
        let reg = unsafe { operand.__bindgen_anon_1.reg };
        if reg == gum::arm64_reg_ARM64_REG_SP || reg == gum::arm64_reg_ARM64_REG_WSP {
            if index == 0 {
                write = true;
            } else {
                read = true;
            }
        }
    }
    (read, write)
}

unsafe fn emit_sp_arithmetic(
    writer: *mut gum::GumArm64Writer,
    word: u32,
    sp_read: bool,
    sp_write: bool,
) {
    let rn = (word >> 5) & 31;
    let rd = word & 31;
    let mut available = [16u32, 17, 15, 14, 13, 12]
        .into_iter()
        .filter(|reg| *reg != rn && *reg != rd);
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

pub(super) unsafe fn rewrite(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    instruction: &gum::cs_insn,
    word: u32,
) -> bool {
    let native_base = state.code_native_base.load(Ordering::Acquire);
    if native_base == 0 {
        return false;
    }
    let source_pc =
        state.code_logical_base.load(Ordering::Acquire) + (instruction.address - native_base);
    let rn = (word >> 5) & 31;
    let rd = word & 31;
    let add_sub_immediate = (word & 0x1f00_0000) == 0x1100_0000;
    let add_sub_extended = (word & 0x1f20_0000) == 0x0b20_0000;
    let logical_immediate = (word & 0x1f00_0000) == 0x1200_0000;
    let (operand_sp_read, operand_sp_write) = sp_operand_roles(instruction);
    let sp_read =
        rn == 31 && (add_sub_immediate || add_sub_extended || logical_immediate && operand_sp_read);
    let sp_write = rd == 31
        && ((add_sub_immediate || add_sub_extended) && (word & (1 << 29)) == 0
            || logical_immediate && operand_sp_write);
    if sp_read || sp_write {
        unsafe { emit_sp_arithmetic(writer, word, sp_read, sp_write) };
    } else if (word & 0x1f00_0000) == 0x1000_0000 {
        unsafe { emit_logical_pc_relative(writer, state, word, instruction.address) };
    } else if (word & 0x3f00_0000) == 0x3900_0000 {
        if (word & 0xc0_0000) == 0x80_0000 && (word >> 30) == 3 {
            // PRFM 是可忽略的提示；不把越界逻辑地址预取到宿主。
            unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
        } else {
            unsafe { emit_memory_plan(writer, state, unsigned_integer_plan(word), source_pc) };
        }
    } else if (word & 0x3f00_0000) == 0x3d00_0000 {
        unsafe { emit_memory_plan(writer, state, unsigned_vector_plan(word), source_pc) };
    } else if is_pair_instruction(instruction.id) {
        if let Some(plan) = pair_plan(word, instruction.id) {
            unsafe { emit_memory_plan(writer, state, plan, source_pc) };
        } else {
            emit_unsupported(writer, source_pc, word);
        }
    } else if (word & 0x3b20_0000) == 0x3800_0000 {
        if let Some(plan) = signed_integer_plan(word) {
            unsafe { emit_memory_plan(writer, state, plan, source_pc) };
        } else {
            emit_unsupported(writer, source_pc, word);
        }
    } else if let Some(plan) = register_offset_plan(word) {
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = structure_vector_plan(instruction, word) {
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = atomic_plan(instruction, word) {
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = dc_zva_plan(word) {
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if (word & 0xff00_0000) == 0xd800_0000 {
        unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
    } else if has_unhandled_memory_operand(instruction, word) {
        emit_unsupported(writer, source_pc, word);
    } else if has_sp_operand(instruction) {
        emit_unsupported(writer, source_pc, word);
    } else {
        return false;
    }
    true
}
