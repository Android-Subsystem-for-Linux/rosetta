//! 访存指令解码:指令字 + capstone 细节到 MemoryPlan 的形状归一。

use core::arch::asm;

use crate::cbinding::gum;

pub(super) struct MemoryPlan {
    pub(super) word: u32,
    pub(super) rn: u32,
    pub(super) base_operand_shift: u32,
    pub(super) base_is_sp: bool,
    pub(super) used_gprs: u32,
    pub(super) access_offset: i64,
    pub(super) register_offset: Option<(u32, u32, u32)>,
    pub(super) align_mask: Option<u64>,
    pub(super) writeback_offset: Option<i64>,
    pub(super) writeback_register: Option<u32>,
    pub(super) post_index: bool,
    pub(super) access_bytes: u64,
    pub(super) write: bool,
    /// 该访存会把基址寄存器本身作为加载目标(如 `ldr x1, [x1]`):
    /// 作为 run 成员发出后必须立即结束 run(钉住值已过期),
    /// 且不得作为 run 起点。
    pub(super) kills_base: bool,
    /// 作为 run 成员发出时用的指令字:与原始字相同,但写回形式
    /// (前/后索引)重编码为等价的非写回形式,偏移/模式字段保持原义;
    /// 钉住地址承担了基址,写回由发射器显式完成。
    pub(super) run_word: u32,
}

pub(super) fn unsigned_integer_plan(word: u32) -> MemoryPlan {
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

pub(super) fn unsigned_vector_plan(word: u32) -> MemoryPlan {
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

pub(super) fn signed_integer_plan(word: u32) -> Option<MemoryPlan> {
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

pub(super) fn is_pair_instruction(id: u32) -> bool {
    matches!(
        id,
        gum::arm64_insn_ARM64_INS_LDP
            | gum::arm64_insn_ARM64_INS_STP
            | gum::arm64_insn_ARM64_INS_LDNP
            | gum::arm64_insn_ARM64_INS_STNP
            | gum::arm64_insn_ARM64_INS_LDPSW
    )
}

pub(super) fn pair_plan(word: u32, id: u32) -> Option<MemoryPlan> {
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

pub(super) fn gpr_register(index: u32) -> gum::arm64_reg {
    match index {
        0..=28 => gum::arm64_reg_ARM64_REG_X0 + index,
        29 => gum::arm64_reg_ARM64_REG_FP,
        30 => gum::arm64_reg_ARM64_REG_LR,
        _ => unreachable!("A64 XZR 不能作为通用寄存器源"),
    }
}

pub(super) fn atomic_plan(instruction: &gum::cs_insn, word: u32) -> Option<MemoryPlan> {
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
        /* 原子族的 write 标志决定故障上报的 WnR,进而决定 sentry 的
         * COW/权限处理——casa/swp/ldadd 等 RMW 必须报写,否则写故障被
         * 当成读故障:页被映射成只读,原子指令永循环(P0 实证)。
         * 位 22 的载荷/存储约定只对 ldxr/stxr 族成立,casa 的位 22 恰为 1,
         * 位运算不可信——按 capstone 指令 ID 判定:仅 load-exclusive 为读。 */
        write: !matches!(
            instruction.id,
            gum::arm64_insn_ARM64_INS_LDAXR
                | gum::arm64_insn_ARM64_INS_LDAXRB
                | gum::arm64_insn_ARM64_INS_LDAXRH
                | gum::arm64_insn_ARM64_INS_LDAXP
                | gum::arm64_insn_ARM64_INS_LDXR
                | gum::arm64_insn_ARM64_INS_LDXRB
                | gum::arm64_insn_ARM64_INS_LDXRH
                | gum::arm64_insn_ARM64_INS_LDXP
        ),
        kills_base: false,
        run_word: word,
    })
}

pub(super) fn dc_zva_plan(word: u32) -> Option<MemoryPlan> {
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

pub(super) fn cache_maintenance_plan(word: u32) -> Option<MemoryPlan> {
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

pub(super) fn register_offset_plan(word: u32) -> Option<MemoryPlan> {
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

pub(super) fn replicate_vector_plan(instruction: &gum::cs_insn, word: u32) -> Option<MemoryPlan> {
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
    /* 写回形态对 run 与全量都必须剥离写回位(写回由两侧各自显式
     * 补发):word 与 run_word 同取剥离形——run_word 保留原字的约定
     * 曾被违反,导致 run 成员指令自带写回 + 显式 add 双重计数
     * (st1 [x],#16 每发一条基址漂移 16B,P0 调查期探针实证)。 */
    let stripped = if post_index {
        word & !((1 << 23) | (31 << 16))
    } else {
        word
    };
    Some(MemoryPlan {
        word: stripped,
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
        run_word: stripped,
    })
}


/// 单元素结构到单通道(ld1/st1..4 {v.T}[lane],[xn]):0x0d 空间且非 *R
/// (replicate 由 replicate_vector_plan 认领)。访存足迹 = 元素宽 × 结构寄存器数,
/// 通道索引/元素形态全部原样穿过。
pub(super) fn single_lane_structure_plan(
    instruction: &gum::cs_insn,
    word: u32,
) -> Option<MemoryPlan> {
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
    let first_vas = arm64.operands[0].vas;
    let element_bytes = element_bytes(first_vas)?;
    if arm64.operands[..vector_count]
        .iter()
        .any(|operand| operand.vas != first_vas)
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


pub(super) fn structure_vector_plan(instruction: &gum::cs_insn, word: u32) -> Option<MemoryPlan> {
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
    /* 与 replicate_vector_plan 同约定:run_word/word 同取剥离写回位
     * 的形态(写回由 run 成员显式补发,指令自带写回会双重计数)。 */
    let stripped = if post_index {
        word & !((1 << 23) | (31 << 16))
    } else {
        word
    };
    Some(MemoryPlan {
        word: stripped,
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
        run_word: stripped,
    })
}

pub(super) fn has_unhandled_memory_operand(instruction: &gum::cs_insn, word: u32) -> bool {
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

pub(super) fn has_sp_operand(instruction: &gum::cs_insn) -> bool {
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

pub(super) fn sp_operand_roles(instruction: &gum::cs_insn) -> (bool, bool) {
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
