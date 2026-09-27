//! ARM64 客体逻辑地址到执行进程地址的指令级转换。

use core::{ffi::c_void, ptr, sync::atomic::Ordering};

use super::fault_sites::{self, FaultKind, FaultSite};
use super::{BAD_GUEST_ADDRESS, CallbackState, EntryLabels, LOGICAL_SP};
use crate::cbinding::gum;

struct MemoryPlan {
    word: u32,
    rn: u32,
    used_gprs: u32,
    access_offset: i64,
    writeback_offset: Option<i64>,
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
        used_gprs: (1u32 << rn) | (1u32 << rt),
        access_offset: offset,
        writeback_offset: None,
        post_index: false,
        access_bytes,
        write: (word >> 22) & 3 == 0,
    }
}

fn signed_integer_plan(word: u32) -> Option<MemoryPlan> {
    if (word & 0x3b20_0000) != 0x3800_0000 || (word >> 26) & 1 != 0 {
        return None;
    }
    let rn = (word >> 5) & 31;
    let rt = word & 31;
    let mode = (word >> 10) & 3;
    let access_bytes = 1u64 << ((word >> 30) & 3);
    let raw_imm = ((word >> 12) & 511) as i64;
    let displacement = (raw_imm << 55) >> 55;
    let writeback = mode == 1 || mode == 3;
    if writeback && rn == rt && rn != 31 {
        return None;
    }
    let normalized_mode = if mode == 2 { 2 } else { 0 };
    Some(MemoryPlan {
        word: (word & !((511 << 12) | (3 << 10))) | (normalized_mode << 10),
        rn,
        used_gprs: (1u32 << rn) | (1u32 << rt),
        access_offset: if mode == 1 { 0 } else { displacement },
        writeback_offset: writeback.then_some(displacement),
        post_index: mode == 1,
        access_bytes,
        write: (word >> 22) & 3 == 0,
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
        used_gprs,
        access_offset: if mode == 1 { 0 } else { displacement },
        writeback_offset: writeback.then_some(displacement),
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
    } else if (w0..=w0 + 28).contains(&reg) {
        1u32 << (reg - w0)
    } else {
        0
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
        gum::arm64_reg_ARM64_REG_X0 + rn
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
        used_gprs,
        access_offset: 0,
        writeback_offset: None,
        post_index: false,
        access_bytes,
        write: lse || (word & (1 << 22)) == 0,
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
        emit_unsupported(writer, source_pc);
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
    if plan.rn == 31 {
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
    } else {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_mov_reg_reg(
                    writer,
                    first_reg,
                    gum::arm64_reg_ARM64_REG_X0 + plan.rn
                ),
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
        gum::gum_arm64_writer_put_instruction(writer, (plan.word & !(31 << 5)) | (first << 5));
    }
    if let Some(writeback_offset) = plan.writeback_offset {
        unsafe {
            assert_ne!(
                gum::gum_arm64_writer_put_sub_reg_reg_reg(writer, first_reg, first_reg, second_reg),
                0
            );
            if plan.post_index && writeback_offset != 0 {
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
            if plan.rn == 31 {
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
                    gum::gum_arm64_writer_put_mov_reg_reg(
                        writer,
                        gum::arm64_reg_ARM64_REG_X0 + plan.rn,
                        first_reg
                    ),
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

fn emit_unsupported(writer: *mut gum::GumArm64Writer, source_pc: u64) {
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
        unsafe {
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, gum::arm64_reg_ARM64_REG_X0 + rd, target)
        },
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
    if (word & 0x1f00_0000) == 0x1000_0000 {
        unsafe { emit_logical_pc_relative(writer, state, word, instruction.address) };
    } else if (word & 0x3f00_0000) == 0x3900_0000 {
        if (word & 0xc0_0000) == 0x80_0000 && (word >> 30) == 3 {
            // PRFM 是可忽略的提示；不把越界逻辑地址预取到宿主。
            unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
        } else {
            unsafe { emit_memory_plan(writer, state, unsigned_integer_plan(word), source_pc) };
        }
    } else if is_pair_instruction(instruction.id) {
        if let Some(plan) = pair_plan(word, instruction.id) {
            unsafe { emit_memory_plan(writer, state, plan, source_pc) };
        } else {
            emit_unsupported(writer, source_pc);
        }
    } else if (word & 0x3b20_0000) == 0x3800_0000 {
        if let Some(plan) = signed_integer_plan(word) {
            unsafe { emit_memory_plan(writer, state, plan, source_pc) };
        } else {
            emit_unsupported(writer, source_pc);
        }
    } else if let Some(plan) = atomic_plan(instruction, word) {
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if (word & 0xff00_0000) == 0xd800_0000 {
        unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
    } else if has_unhandled_memory_operand(instruction, word) {
        emit_unsupported(writer, source_pc);
    } else {
        return false;
    }
    true
}
