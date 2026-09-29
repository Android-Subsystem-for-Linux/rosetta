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
    /// 该访存会把基址寄存器本身作为加载目标(如 `ldr x1, [x1]`):
    /// 作为 run 成员发出后必须立即结束 run(钉住值已过期),
    /// 且不得作为 run 起点。
    kills_base: bool,
    /// 作为 run 成员发出时用的指令字:与原始字相同,但写回形式
    /// (前/后索引)重编码为等价的非写回形式,偏移/模式字段保持原义;
    /// 钉住地址承担了基址,写回由发射器显式完成。
    run_word: u32,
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
        kills_base: (word >> 22) & 3 != 0 && rt == rn,
        run_word: word,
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
        kills_base: false,
        run_word: word,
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
        kills_base: !vector && opc != 0 && rt == rn,
        // 前索引(11)→ 无缩放(00)保留 imm9;后索引(01)→ 无缩放零偏移
        run_word: if mode == 3 {
            word & !(3 << 10)
        } else if mode == 1 {
            word & !((511 << 12) | (3 << 10))
        } else {
            word
        },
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
        kills_base: !vector && (word >> 22) & 1 != 0 && (rt == rn || rt2 == rn),
        // 前索引(11)→ 带符号偏移(10)保留 imm7;后索引(01)→ 带符号零偏移
        run_word: if mode == 3 {
            (word & !(3 << 23)) | (2 << 23)
        } else if mode == 1 {
            (word & !((127 << 15) | (3 << 23))) | (2 << 23)
        } else {
            word
        },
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
        kills_base: false,
        run_word: word,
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
        kills_base: false,
        run_word: word,
    })
}

fn cache_maintenance_plan(word: u32) -> Option<MemoryPlan> {
    // 用户态 JIT 用 DC CVAU 清理数据缓存，再以 IC IVAU 使新指令可见。
    // 两条指令均以 Rt 指定地址，而非普通访存的 Rn 字段。
    if !matches!(word & !31, 0xd50b_7b20 | 0xd50b_7520) {
        return None;
    }
    let rn = word & 31;
    Some(MemoryPlan {
        word,
        rn,
        base_operand_shift: 0,
        base_is_sp: false,
        used_gprs: 1u32 << rn,
        access_offset: 0,
        register_offset: None,
        align_mask: None,
        writeback_offset: None,
        writeback_register: None,
        post_index: false,
        access_bytes: 1,
        write: false,
        kills_base: false,
        run_word: word,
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
        kills_base: false,
        run_word: word,
    })
}

fn replicate_vector_plan(instruction: &gum::cs_insn, word: u32) -> Option<MemoryPlan> {
    // LD1R/LD2R/LD3R/LD4R 把相邻元素复制到各寄存器全部通道;内存足迹为
    // 元素大小×寄存器数(如 LD4R.4s 读 16 字节),不是整向量宽度。
    if word & 0x3e00_0000 != 0x0c00_0000
        || !matches!(
            instruction.id,
            gum::arm64_insn_ARM64_INS_LD1R
                | gum::arm64_insn_ARM64_INS_LD2R
                | gum::arm64_insn_ARM64_INS_LD3R
                | gum::arm64_insn_ARM64_INS_LD4R
        )
        || instruction.detail.is_null()
    {
        return None;
    }
    let arm64 = unsafe { &(*instruction.detail).__bindgen_anon_1.arm64 };
    let post_index = word & (1 << 23) != 0;
    let op_count = usize::from(arm64.op_count);
    if op_count > arm64.operands.len() {
        return None;
    }
    let vector_count = arm64.operands[..op_count]
        .iter()
        .position(|operand| operand.type_ == gum::arm64_op_type_ARM64_OP_MEM)?;
    if arm64.writeback != post_index
        || op_count < vector_count + 1
        || op_count > vector_count + 2
        || !post_index && op_count != vector_count + 1
        || arm64.operands[..vector_count]
            .iter()
            .any(|operand| operand.type_ != gum::arm64_op_type_ARM64_OP_REG)
        || arm64.operands[vector_count].type_ != gum::arm64_op_type_ARM64_OP_MEM
    {
        return None;
    }
    let expected_vectors = match instruction.id {
        gum::arm64_insn_ARM64_INS_LD1R => 1,
        gum::arm64_insn_ARM64_INS_LD2R => 2,
        gum::arm64_insn_ARM64_INS_LD3R => 3,
        gum::arm64_insn_ARM64_INS_LD4R => 4,
        _ => return None,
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
    let element_bytes = 1u64 << ((word >> 10) & 3);
    let access_bytes = element_bytes * vector_count as u64;
    let rm = (word >> 16) & 31;
    if post_index && op_count == vector_count + 2 {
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
        write: false,
        kills_base: false,
        run_word: word,
    })
}


/// 单元素结构到单通道(ld1/st1..4 {v.T}[lane],[xn]):0x0d 空间且非 *R
/// (replicate 由 replicate_vector_plan 认领)。访存足迹 = 元素宽 × 结构寄存器数,
/// 通道索引/元素形态全部原样穿过。
fn single_lane_structure_plan(instruction: &gum::cs_insn, word: u32) -> Option<MemoryPlan> {
    if word & 0x3f00_0000 != 0x0d00_0000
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
    if op_count > arm64.operands.len() {
        return None;
    }
    let vector_count = arm64.operands[..op_count]
        .iter()
        .position(|operand| operand.type_ == gum::arm64_op_type_ARM64_OP_MEM)?;
    if arm64.writeback != post_index
        || !(1..=4).contains(&vector_count)
        || op_count < vector_count + 1
        || op_count > vector_count + 2
        || !post_index && op_count != vector_count + 1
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
    let element_bytes = |vas: u32| -> Option<u64> {
        Some(match vas {
            gum::arm64_vas_ARM64_VAS_16B
            | gum::arm64_vas_ARM64_VAS_8B
            | gum::arm64_vas_ARM64_VAS_4B
            | gum::arm64_vas_ARM64_VAS_1B => 1,
            gum::arm64_vas_ARM64_VAS_8H
            | gum::arm64_vas_ARM64_VAS_4H
            | gum::arm64_vas_ARM64_VAS_2H
            | gum::arm64_vas_ARM64_VAS_1H => 2,
            gum::arm64_vas_ARM64_VAS_4S
            | gum::arm64_vas_ARM64_VAS_2S
            | gum::arm64_vas_ARM64_VAS_1S => 4,
            gum::arm64_vas_ARM64_VAS_2D | gum::arm64_vas_ARM64_VAS_1D => 8,
            _ => return None,
        })
    };
    let first_vas = unsafe { arm64.operands[0].vas };
    let element_bytes = element_bytes(first_vas)?;
    if arm64.operands[..vector_count]
        .iter()
        .any(|operand| unsafe { operand.vas } != first_vas)
    {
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
    let access_bytes = element_bytes * vector_count as u64;
    let rm = (word >> 16) & 31;
    if post_index && op_count == vector_count + 2 {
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
        kills_base: false,
        run_word: word,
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
    if op_count > arm64.operands.len() {
        return None;
    }
    let vector_count = arm64.operands[..op_count]
        .iter()
        .position(|operand| operand.type_ == gum::arm64_op_type_ARM64_OP_MEM)?;
    if arm64.writeback != post_index
        || !(1..=4).contains(&vector_count)
        || op_count < vector_count + 1
        || op_count > vector_count + 2
        || !post_index && op_count != vector_count + 1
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
    if post_index && op_count == vector_count + 2 {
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
        kills_base: false,
        run_word: word,
    })
}

unsafe fn emit_memory_plan(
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

// ---------------------------------------------------------------------------
// 块内访存 run 摊销
//
// run 激活期间,x16 钉住 native_base + mask(客体基址)(宿主可执行地址),
// x17 钉住 mask(客体基址)(逻辑地址,TBI 顶字节已清);客体 x16/x17 的原值
// 按 stp x16,x17,[sp,#-16]! 保存在原生栈顶,即故障恢复约定的 [sp]/[sp+8]。
//
// run 成员的访存指令只改基址字段为 x16 原样发出(1 条);只有越出已验证
// 区间时才补一次扩展检查。已验证区间以钉住基址的静态偏移记账
// [floor_rel, ceiling_rel):成员访存完全落在区间内就免检查。
//
// 生命周期铁律(破坏任意一条都会向客体泄漏钉住值):
// - 任何"全量翻译"(emit_memory_plan 等)不得在 run 激活时发出:它会把
//   钉住值当作客体值保存进自己的故障帧。先 flush。
// - 任何读写 x16/x17/基址寄存器的指令、写逻辑 SP 槽的指令、callout、
//   块结束之前,必须先 flush。
// - run 期间只允许 verbatim_run_safe 白名单内的指令原样穿过。
// - run 内故障点:访存指令本身的元数据记 Memory{16,17}(恢复自栈顶);
//   越界慢路径在 brk 前先把所有寄存器恢复干净(Bounds 约定)。
//
// 已知语义边界:钉住基址做 mask(B)+off,而硬件语义是 mask(B+off);
// 仅在 B 低 56 位距 2^56 不足一个偏移量(即地址部分本身 ≥2^56-32K,早已
// 越出客体窗口)时才可能分叉为误报 SIGSEGV,不会产生错误访存。

const TBI_MASK: u64 = 0x00ff_ffff_ffff_ffff;

#[derive(Default)]
pub(crate) struct RunState {
    active: bool,
    base_is_sp: bool,
    rn: u32,
    floor_rel: i64,
    ceiling_rel: i64,
}

impl RunState {
    pub(crate) fn flush(&mut self, writer: *mut gum::GumArm64Writer) {
        if self.active {
            assert_ne!(
                unsafe {
                    gum::gum_arm64_writer_put_pop_reg_reg(
                        writer,
                        gum::arm64_reg_ARM64_REG_X16,
                        gum::arm64_reg_ARM64_REG_X17,
                    )
                },
                0
            );
            self.active = false;
        }
    }

    fn matches(&self, plan: &MemoryPlan) -> bool {
        self.active && self.rn == plan.rn && self.base_is_sp == plan.base_is_sp
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    /// 白名单检查用的基址寄存器号。注意 MemoryPlan.base_is_sp 是寻址模式
    /// 属性(rn==31 时解释为 SP),不是"本次访问用了 sp";真正的 sp 基址
    /// 仅当 rn==31 && base_is_sp。sp 基址的 run 没有会被白名单指令写到的
    /// 真实寄存器(sp 改写只经 rewrite 路径,那里总是先 flush),用不存在
    /// 的寄存器号表示。
    pub(crate) fn base(&self) -> u32 {
        if self.rn == 31 && self.base_is_sp {
            u32::MAX
        } else {
            self.rn
        }
    }
}

/// 诊断开关:ROSETTA_DISABLE_RUN=1 时 run 摊销整体停用(全量路径)。
fn run_disabled() -> bool {
    static DISABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DISABLE.get_or_init(|| std::env::var_os("ROSETTA_DISABLE_RUN").is_some())
}

/// run 资格:无寄存器偏移、无对齐操作、不占用 x16/x17、偏移量能用
/// 单条 add/sub 立即数覆盖的访存;写回形式只允许立即数写回且基址为
/// 普通寄存器。窗口必须是 [0, 2^k)。
fn run_eligible(state: &CallbackState, plan: &MemoryPlan) -> bool {
    if run_disabled() {
        return false;
    }
    if plan.register_offset.is_some()
        || plan.writeback_register.is_some()
        || plan.align_mask.is_some()
        || plan.used_gprs & ((1 << 16) | (1 << 17)) != 0
    {
        return false;
    }
    // 写回形式:只允许立即数写回且基址是普通寄存器(sp 写回要走逻辑槽,
    // 多步操作不划算;写回量必须落在立即数范围)。
    if let Some(disp) = plan.writeback_offset {
        if plan.rn == 31 || !(-4095..=4095).contains(&disp) {
            return false;
        }
    }
    if state.code_logical_base.load(Ordering::Acquire) != 0 {
        return false;
    }
    let size = state.code_mapping_size.load(Ordering::Acquire);
    if !size.is_power_of_two() {
        return false;
    }
    // 检查算术要求 off 与 off+bytes-1 都能用一条 add/sub 立即数表达。
    let last = plan.access_offset + plan.access_bytes as i64 - 1;
    (-4095..=4095).contains(&plan.access_offset) && (-4095..=4095).contains(&last)
}

/// 立即数加减(带符号,|v| ≤ 4095)。
unsafe fn emit_add_signed(writer: *mut gum::GumArm64Writer, reg: u32, value: i64) {

    unsafe {        let gum_reg = gum::arm64_reg_ARM64_REG_X0 + reg;
        if value >= 0 {
            assert_ne!(
                gum::gum_arm64_writer_put_add_reg_reg_imm(writer, gum_reg, gum_reg, value as u64),
                0
            );
        } else {
            assert_ne!(
                gum::gum_arm64_writer_put_sub_reg_reg_imm(writer, gum_reg, gum_reg, (-value) as u64),
                0
            );
        }

    }
}

/// 越界慢路径:把出界的客体地址记入 BAD_GUEST_ADDRESS 槽,恢复所有
/// 寄存器后 brk,并登记 Bounds 故障点。
///
/// # Safety
/// 与 emit_memory_plan 相同;调用时栈布局必须是 [x16 客体值, x17 客体值],
/// scratch_saved 指示栈上是否还压着一个 x15 保存帧。
unsafe fn emit_run_bounds_slow(
    writer: *mut gum::GumArm64Writer,
    offset: i64,
    scratch_saved: bool,
    label: *const c_void,
    source_pc: u64,
    write: bool,
) {

    unsafe {        let x15 = gum::arm64_reg_ARM64_REG_X15;
        let x16 = gum::arm64_reg_ARM64_REG_X16;
        let x17 = gum::arm64_reg_ARM64_REG_X17;
        let xzr = gum::arm64_reg_ARM64_REG_XZR;
        assert_ne!(gum::gum_arm64_writer_put_label(writer, label), 0);
        // 出界客体地址 = mask(x17 + off);此时钉住寄存器可以牺牲。
        assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x15, x17), 0);
        if offset != 0 {
            emit_add_signed(writer, 15, offset);
        }
        assert_ne!(
            gum::gum_arm64_writer_put_and_reg_reg_imm(writer, x15, x15, TBI_MASK),
            0
        );
        let bad_address = BAD_GUEST_ADDRESS.with(|slot| slot.as_ptr() as u64);
        assert_ne!(gum::gum_arm64_writer_put_ldr_reg_u64(writer, x16, bad_address), 0);
        assert_ne!(gum::gum_arm64_writer_put_str_reg_reg_offset(writer, x15, x16, 0), 0);
        if scratch_saved {
            assert_ne!(gum::gum_arm64_writer_put_pop_reg_reg(writer, x15, xzr), 0);
        }
        assert_ne!(gum::gum_arm64_writer_put_pop_reg_reg(writer, x16, x17), 0);
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Bounds { write },
            },
        );
        gum::gum_arm64_writer_put_brk_imm(writer, 0x436);

    }
}

/// run 建立:与全量路径等价的完整检查,结束后 x16/x17 保持钉住。
unsafe fn emit_run_start(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: &MemoryPlan,
    source_pc: u64,
    run: &mut RunState,
) {

    unsafe {        let size = state.code_mapping_size.load(Ordering::Acquire);
        let shift = size.trailing_zeros();
        let native_base = state.code_native_base.load(Ordering::Acquire);
        let off = plan.access_offset;
        let bytes = plan.access_bytes;
        let x15 = gum::arm64_reg_ARM64_REG_X15;
        let x16 = gum::arm64_reg_ARM64_REG_X16;
        let x17 = gum::arm64_reg_ARM64_REG_X17;
        let xzr = gum::arm64_reg_ARM64_REG_XZR;
        let labels = Box::new(EntryLabels {
            skip: 0,
            done: 0,
            after: 0,
        });
        let slow = ptr::addr_of!(labels.skip).cast::<c_void>();
        let valid = ptr::addr_of!(labels.done).cast::<c_void>();
        state
            .entry_labels
            .lock()
            .expect("访存标签表损坏")
            .push(labels);
        gum::gum_arm64_writer_put_push_reg_reg(writer, x16, x17);
        // x17 = mask(客体基址)
        if plan.rn == 31 && plan.base_is_sp {
            let sp = LOGICAL_SP.with(|slot| slot.as_ptr() as u64);
            assert_ne!(gum::gum_arm64_writer_put_ldr_reg_u64(writer, x17, sp), 0);
            assert_ne!(gum::gum_arm64_writer_put_ldr_reg_reg_offset(writer, x17, x17, 0), 0);
        } else if plan.rn == 31 {
            assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x17, xzr), 0);
        } else {
            assert_ne!(
                gum::gum_arm64_writer_put_mov_reg_reg(writer, x17, gpr_register(plan.rn)),
                0
            );
        }
        assert_ne!(
            gum::gum_arm64_writer_put_and_reg_reg_imm(writer, x17, x17, TBI_MASK),
            0
        );
        // x16 = mask(B + off)(有效客体地址;先加偏移再掩码,与全量路径一致)
        if off != 0 {
            assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x16, x17), 0);
            emit_add_signed(writer, 16, off);
            assert_ne!(
                gum::gum_arm64_writer_put_and_reg_reg_imm(writer, x16, x16, TBI_MASK),
                0
            );
        } else {
            assert_ne!(gum::gum_arm64_writer_put_mov_reg_reg(writer, x16, x17), 0);
        }
        // 边界检查:(x16 + bytes - 1) >> shift == 0;scratch 用 x15 保存。
        gum::gum_arm64_writer_put_push_reg_reg(writer, x15, xzr);
        if bytes > 1 {
            assert_ne!(
                gum::gum_arm64_writer_put_add_reg_reg_imm(writer, x15, x16, bytes - 1),
                0
            );
            gum::gum_arm64_writer_put_instruction(
                writer,
                0xd340_fc00 | (shift << 16) | (15 << 5) | 15,
            );
        } else {
            gum::gum_arm64_writer_put_instruction(
                writer,
                0xd340_fc00 | (shift << 16) | (16 << 5) | 15,
            );
        }
        gum::gum_arm64_writer_put_cbz_reg_label(writer, x15, valid);
        emit_run_bounds_slow(writer, off, true, slow, source_pc, plan.write);
        assert_ne!(gum::gum_arm64_writer_put_label(writer, valid), 0);
        // x16 = 宿主地址
        assert_ne!(
            gum::gum_arm64_writer_put_ldr_reg_u64(writer, x15, native_base),
            0
        );
        assert_ne!(gum::gum_arm64_writer_put_add_reg_reg_reg(writer, x16, x16, x15), 0);
        gum::gum_arm64_writer_put_pop_reg_reg(writer, x15, xzr);
        // 访存本体:基址换成 x16,偏移已由 x16 吸收(用归零偏移的计划字)。
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Memory {
                    scratch_a: 16,
                    scratch_b: 17,
                    scratch_c: 31,
                    access_bytes: bytes,
                    write: plan.write,
                },
            },
        );
        gum::gum_arm64_writer_put_instruction(writer, (plan.word & !(31 << 5)) | (16 << 5));
        // 钉住点跟随写回后的客体基址。
        let mut base_disp = 0i64;
        if let Some(disp) = plan.writeback_offset {
            // 访存已成功才执行到这里:客体基址寄存器 += disp。
            // 前索引的有效地址本就是新基址(off == disp),钉住地址免调;
            // 后索引要把钉住地址前移 disp。
            emit_add_signed(writer, plan.rn, disp);
            if plan.post_index {
                emit_add_signed(writer, 16, disp);
            }
            emit_add_signed(writer, 17, disp);
            base_disp = -disp;
        } else if off != 0 {
            // 钉住基址本身:x16 = 宿主(B) = 宿主(有效地址) - off。
            emit_add_signed(writer, 16, -off);
        }
        run.active = true;
        run.base_is_sp = plan.base_is_sp;
        run.rn = plan.rn;
        run.floor_rel = off + base_disp;
        run.ceiling_rel = off + bytes as i64 + base_disp;

    }
}

/// run 成员访存:区间内 1 条;区间外先扩展检查。
/// 写回成员在访存成功后依次更新客体基址寄存器与两个钉住值。
unsafe fn emit_run_member(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: &MemoryPlan,
    source_pc: u64,
    run: &mut RunState,
) {

    unsafe {        let off = plan.access_offset;
        let bytes = plan.access_bytes as i64;
        let covered = off >= run.floor_rel && off + bytes <= run.ceiling_rel;
        if !covered {
            let size = state.code_mapping_size.load(Ordering::Acquire);
            let shift = size.trailing_zeros();
            let x15 = gum::arm64_reg_ARM64_REG_X15;
            let xzr = gum::arm64_reg_ARM64_REG_XZR;
            let labels = Box::new(EntryLabels {
                skip: 0,
                done: 0,
                after: 0,
            });
            let slow = ptr::addr_of!(labels.skip).cast::<c_void>();
            let valid = ptr::addr_of!(labels.done).cast::<c_void>();
            state
                .entry_labels
                .lock()
                .expect("访存标签表损坏")
                .push(labels);
            gum::gum_arm64_writer_put_push_reg_reg(writer, x15, xzr);
            // x15 = mask(B) + off + bytes - 1(钉住值不跨越 2^56,免掩码)
            assert_ne!(
                gum::gum_arm64_writer_put_mov_reg_reg(writer, x15, gum::arm64_reg_ARM64_REG_X17),
                0
            );
            emit_add_signed(writer, 15, off + bytes - 1);
            gum::gum_arm64_writer_put_instruction(writer, 0xd340_fc00 | (shift << 16) | (15 << 5) | 15);
            gum::gum_arm64_writer_put_cbz_reg_label(writer, x15, valid);
            emit_run_bounds_slow(writer, off, true, slow, source_pc, plan.write);
            assert_ne!(gum::gum_arm64_writer_put_label(writer, valid), 0);
            gum::gum_arm64_writer_put_pop_reg_reg(writer, x15, xzr);
            // 区间记账:相接则合并,相离则重置(绝不让空洞混入已验证区间)。
            if off <= run.ceiling_rel && off + bytes >= run.floor_rel {
                run.floor_rel = run.floor_rel.min(off);
                run.ceiling_rel = run.ceiling_rel.max(off + bytes);
            } else {
                run.floor_rel = off;
                run.ceiling_rel = off + bytes;
            }
        }
        fault_sites::record(
            (*writer).pc,
            FaultSite {
                source_pc,
                kind: FaultKind::Memory {
                    scratch_a: 16,
                    scratch_b: 17,
                    scratch_c: 31,
                    access_bytes: plan.access_bytes,
                    write: plan.write,
                },
            },
        );
        gum::gum_arm64_writer_put_instruction(writer, (plan.run_word & !(31 << 5)) | (16 << 5));
        if let Some(disp) = plan.writeback_offset {
            // 写回:先客体基址寄存器,再钉住值;已验证区间相对新基址平移。
            emit_add_signed(writer, plan.rn, disp);
            emit_add_signed(writer, 17, disp);
            emit_add_signed(writer, 16, disp);
            run.floor_rel -= disp;
            run.ceiling_rel -= disp;
        }

    }
}

/// 按 run 规则分发射访存计划;word 是原始指令字。
unsafe fn emit_maybe_run(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    plan: MemoryPlan,
    word: u32,
    source_pc: u64,
    run: &mut RunState,
) {
    if run_eligible(state, &plan) {
        if run.matches(&plan) {
            // 加载目标覆盖基址寄存器时,本次访存仍用旧钉住值(语义正确),
            // 但钉住值随即过期:发出后立即结束 run。
            let kills_base = plan.kills_base;
            unsafe { emit_run_member(writer, state, &plan, source_pc, run) };
            if kills_base {
                run.flush(writer);
            }
        } else if plan.kills_base {
            // 基址会被自身覆盖的访存不作为 run 起点。
            run.flush(writer);
            unsafe { emit_memory_plan(writer, state, plan, source_pc) };
        } else {
            run.flush(writer);
            unsafe { emit_run_start(writer, state, &plan, source_pc, run) };
        }
    } else {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    }
}

/// run 激活期间允许原样穿过的指令白名单:仅从指令字解码,
/// 证明不读写 x16/x17/基址寄存器的常见整数指令。不在名单内的一律
/// flush,绝不猜测。
pub(crate) fn verbatim_run_safe(word: u32, base: u32) -> bool {
    let pinned = |r: u32| r == 16 || r == 17 || r == base;
    let rd = word & 31;
    let rn = (word >> 5) & 31;
    let rm = (word >> 16) & 31;
    if word == 0xd503_201f {
        return true; // nop
    }
    // movn/movz/movk(opc=01 保留除外):只写 Rd
    if (word & 0x1f80_0000) == 0x1280_0000 && (word & 0x6000_0000) != 0x2000_0000 {
        return !pinned(rd);
    }
    // add/sub 立即数(无 sp 的才会走到这里)
    if (word & 0x1f00_0000) == 0x1100_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    // add/sub 移位寄存器
    if (word & 0x1f00_0000) == 0x0b00_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // add/sub 扩展寄存器(无 sp 的才会走到这里)
    if (word & 0x1f20_0000) == 0x0b20_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // 逻辑立即数
    if (word & 0x1f00_0000) == 0x1200_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    // 逻辑移位寄存器
    if (word & 0x1f00_0000) == 0x0a00_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // 位域(sbfm/ubfm/bfm)
    if (word & 0x1f80_0000) == 0x1300_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    // 抽取(extr/ror)
    if (word & 0x1f80_0000) == 0x1380_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // 乘加/乘减:Rd, Rn, Rm, Ra
    if (word & 0x1f00_0000) == 0x1b00_0000 {
        let ra = (word >> 10) & 31;
        return !pinned(rd) && !pinned(rn) && !pinned(rm) && !pinned(ra);
    }
    // 数据处理两源(lslv/lsrv/asrv/rorv/udiv/sdiv/...)
    if (word & 0x1fe0_0000) == 0x1ac0_0000 {
        return !pinned(rd) && !pinned(rn) && !pinned(rm);
    }
    // 数据处理单源(rbit/rev/clz/cls)
    if (word & 0x1fe0_0000) == 0x5ac0_0000 {
        return !pinned(rd) && !pinned(rn);
    }
    false
}

fn emit_unsupported(writer: *mut gum::GumArm64Writer, source_pc: u64, word: u32) {
    #[cfg(debug_assertions)]
    eprintln!("rosetta: 暂不支持 A64 指令 pc={source_pc:#x} word={word:#010x}");
    // TODO(诊断,定位后回收):x64(box64)SIGILL 定位——记录拒译指令字。
    {
        static UNSUP_SEQ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
        if UNSUP_SEQ.fetch_add(1, Ordering::Relaxed) < 8 {
            crate::worker::bootlog(&format!(
                "unsup pc={source_pc:#x} word={word:#010x}"
            ));
        }
    }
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

unsafe fn emit_literal_load(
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

pub(super) unsafe fn rewrite(
    writer: *mut gum::GumArm64Writer,
    state: &CallbackState,
    instruction: &gum::cs_insn,
    word: u32,
    run: &mut RunState,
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
        run.flush(writer);
        unsafe { emit_sp_arithmetic(writer, word, sp_read, sp_write) };
    } else if (word & 0x1f00_0000) == 0x1000_0000 {
        run.flush(writer);
        unsafe { emit_logical_pc_relative(writer, state, word, instruction.address) };
    } else if (word & 0x3b00_0000) == 0x1800_0000 {
        run.flush(writer);
        unsafe { emit_literal_load(writer, state, source_pc, word) };
    } else if (word & 0x3f00_0000) == 0x3900_0000 {
        if (word & 0xc0_0000) == 0x80_0000 && (word >> 30) == 3 {
            // PRFM 是可忽略的提示;不把越界逻辑地址预取到宿主。
            // nop 不触碰任何寄存器,run 保持激活。
            unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
        } else {
            unsafe {
                emit_maybe_run(writer, state, unsigned_integer_plan(word), word, source_pc, run)
            };
        }
    } else if (word & 0x3f00_0000) == 0x3d00_0000 {
        unsafe { emit_maybe_run(writer, state, unsigned_vector_plan(word), word, source_pc, run) };
    } else if is_pair_instruction(instruction.id) {
        if let Some(plan) = pair_plan(word, instruction.id) {
            unsafe { emit_maybe_run(writer, state, plan, word, source_pc, run) };
        } else {
            run.flush(writer);
            emit_unsupported(writer, source_pc, word);
        }
    } else if (word & 0x3b20_0000) == 0x3800_0000 {
        if let Some(plan) = signed_integer_plan(word) {
            unsafe { emit_maybe_run(writer, state, plan, word, source_pc, run) };
        } else {
            run.flush(writer);
            emit_unsupported(writer, source_pc, word);
        }
    } else if let Some(plan) = register_offset_plan(word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = structure_vector_plan(instruction, word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = replicate_vector_plan(instruction, word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = single_lane_structure_plan(instruction, word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = atomic_plan(instruction, word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = dc_zva_plan(word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if let Some(plan) = cache_maintenance_plan(word) {
        run.flush(writer);
        unsafe { emit_memory_plan(writer, state, plan, source_pc) };
    } else if (word & 0xff00_0000) == 0xd800_0000 {
        // xpaclri 等指针认证提示:nop 化,run 保持激活。
        unsafe { gum::gum_arm64_writer_put_instruction(writer, 0xd503_201f) };
    } else if has_unhandled_memory_operand(instruction, word) {
        run.flush(writer);
        emit_unsupported(writer, source_pc, word);
    } else if has_sp_operand(instruction) {
        run.flush(writer);
        emit_unsupported(writer, source_pc, word);
    } else {
        return false;
    }
    true
}
