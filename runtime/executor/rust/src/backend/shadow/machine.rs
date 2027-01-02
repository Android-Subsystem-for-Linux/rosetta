//! 发射后核对用的 A64 字效果：可能写入的 GPR、读取的影子寄存器与直接分支。
//! 只服务于影子校验，宁可多报写入（多报只会让校验失败、整体放弃影子）。

/// 可能写入全部 GPR。
const ALL: u32 = 0x7fff_ffff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) struct Effect {
    /// 位 n 表示可能写 Xn（n ≤ 30）；SP/XZR 不计。
    pub writes: u32,
    /// 位 k 表示把第 k 个影子寄存器读作访存基址或寄存器操作数。
    pub reads: u8,
    /// 直接分支目标相对本字的字节偏移。
    pub branch: Option<i64>,
    /// ADR 求出的产物内地址可能被间接跳入。
    pub address: Option<i64>,
    pub falls_through: bool,
}

fn gpr(field: u32) -> u32 {
    if field < 31 { 1 << field } else { 0 }
}

fn shadow(field: u32, regs: &[Option<u8>]) -> u8 {
    regs.iter()
        .enumerate()
        .find_map(|(k, r)| {
            (*r).is_some_and(|r| u32::from(r) == field)
                .then_some(1u8 << k)
        })
        .unwrap_or(0)
}

fn signed(value: u32, bits: u32) -> i64 {
    i64::from((value << (32 - bits)) as i32 >> (32 - bits))
}

pub(in crate::backend) fn effect(word: u32, regs: &[Option<u8>]) -> Effect {
    let mut effect = Effect {
        writes: 0,
        reads: 0,
        branch: None,
        address: None,
        falls_through: true,
    };
    let (rd, rn, rm) = (word & 31, (word >> 5) & 31, (word >> 16) & 31);
    match (word >> 25) & 15 {
        // 数据处理（立即数）。PC 相对寻址与宽立即数没有 Rn 字段。
        0b1000 | 0b1001 => {
            effect.writes = gpr(rd);
            let class = (word >> 23) & 7;
            if !matches!(class, 0b000 | 0b001 | 0b101) {
                effect.reads = shadow(rn, regs);
            }
            if word & 0x9f00_0000 == 0x1000_0000 {
                effect.address = Some(signed(((word >> 5) & 0x7ffff) << 2 | (word >> 29) & 3, 21));
            }
        }
        0b1010 | 0b1011 => branch(word, regs, &mut effect),
        // 数据处理（寄存器）；CCMP/CCMN 只写 NZCV，三源形式另读 Ra。
        0b0101 | 0b1101 => {
            if word & 0x1fe0_0000 != 0x1a40_0000 {
                effect.writes = gpr(rd);
            }
            effect.reads = shadow(rn, regs) | shadow(rm, regs);
            if word & 0x1f00_0000 == 0x1b00_0000 {
                effect.reads |= shadow((word >> 10) & 31, regs);
            }
        }
        0b0111 | 0b1111 => effect.writes = simd_writes(word),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => memory(word, regs, &mut effect),
        // UDF 产生同步异常，不落到下一字。
        0b0000 if word >> 16 == 0 => effect.falls_through = false,
        _ => effect.writes = ALL,
    }
    effect
}

fn branch(word: u32, regs: &[Option<u8>], effect: &mut Effect) {
    let rd = word & 31;
    if word & 0x7c00_0000 == 0x1400_0000 {
        // B/BL：imm26。
        effect.branch = Some(signed(word & 0x03ff_ffff, 26) * 4);
        if word >> 31 == 0 {
            effect.falls_through = false;
        } else {
            effect.writes = gpr(30);
        }
    } else if word & 0xff00_0010 == 0x5400_0000 {
        effect.branch = Some(signed((word >> 5) & 0x7ffff, 19) * 4);
    } else if word & 0x7e00_0000 == 0x3400_0000 {
        effect.branch = Some(signed((word >> 5) & 0x7ffff, 19) * 4);
        effect.reads = shadow(rd, regs);
    } else if word & 0x7e00_0000 == 0x3600_0000 {
        effect.branch = Some(signed((word >> 5) & 0x3fff, 14) * 4);
        effect.reads = shadow(rd, regs);
    } else if word & 0xfe00_0000 == 0xd600_0000 {
        // BR/BLR/RET：目标在产物外或未知；BLR 返回后继续。
        // RET x30（0xd65f_03c0）用于 x86/x64 硬件 RSB 返回栈，x30 承载宿主返回垫地址，不读基址影子。
        if word != 0xd65f_03c0 {
            effect.reads = shadow((word >> 5) & 31, regs);
        }
        if (word >> 21) & 15 == 1 {
            effect.writes = gpr(30);
        } else {
            effect.falls_through = false;
        }
    } else if word & 0xff00_0000 == 0xd400_0000 {
        // SVC/BRK 等异常生成：不写 GPR。
    } else if word & 0xffc0_0000 == 0xd500_0000 {
        // 系统指令：MRS/SYSL（L=1）写 Rt。
        if word & (1 << 21) != 0 {
            effect.writes = gpr(rd);
        }
    } else {
        effect.writes = ALL;
    }
}

/// SIMD/FP 类中只有浮点↔整数转换（含定点 FCVTZS/FCVTZU）与 UMOV/SMOV 写 GPR。
fn simd_writes(word: u32) -> u32 {
    let rd = word & 31;
    if word & 0x7f20_fc00 == 0x1e20_0000 {
        // SCVTF/UCVTF 与从通用寄存器的 FMOV（opcode 010/011/111）写向量。
        return if matches!((word >> 16) & 7, 2 | 3 | 7) {
            0
        } else {
            gpr(rd)
        };
    }
    if word & 0x7f20_0000 == 0x1e00_0000 && ((word >> 19) & 3) == 3 && ((word >> 16) & 7) <= 1 {
        // 定点浮点转整数 FCVTZS / FCVTZU Xd/Wd, Sn/Dn, #fbits。
        return gpr(rd);
    }
    if word & 0x9fe0_8400 == 0x0e00_0400 && matches!((word >> 11) & 15, 0b0101 | 0b0111) {
        return gpr(rd);
    }
    0
}

fn memory(word: u32, regs: &[Option<u8>], effect: &mut Effect) {
    let (rt, rn, rm, rt2) = (
        word & 31,
        (word >> 5) & 31,
        (word >> 16) & 31,
        (word >> 10) & 31,
    );
    let vector = word & (1 << 26) != 0;
    effect.reads = shadow(rn, regs);
    match (word >> 27) & 7 {
        // 排他、有序与 CAS：STLR* 仅读基址与数据源不写 GPR，其余按全写集保守处理。
        0b001 if !vector => {
            if (word & 0x3fff_fc00) == 0x089f_fc00 {
                effect.reads |= shadow(rt, regs);
            } else {
                effect.writes = gpr(rt) | gpr(rt + 1) | gpr(rm) | gpr(rm + 1) | gpr(rt2);
            }
        }
        // SIMD 结构访存：后索引写回 Rn。
        0b001 => {
            if word & (1 << 23) != 0 {
                effect.writes = gpr(rn);
            }
        }
        // 字面量载入没有 Rn；LRCPC2 标量与 LRCPC3 SIMD LDAPUR/STLUR 精确建模，其余 011 按未知处理。
        0b011 => {
            if (word >> 24) & 3 == 0 {
                effect.reads = 0;
                if !vector && (word >> 30) != 3 {
                    effect.writes = gpr(rt);
                }
            } else if (word & 0x3f20_0c00) == 0x1900_0000 {
                let opc = (word >> 22) & 3;
                effect.reads = shadow(rn, regs) | if opc == 0 { shadow(rt, regs) } else { 0 };
                effect.writes = if opc != 0 { gpr(rt) } else { 0 };
            } else if (word & 0x3f20_0c00) == 0x1d00_0800 {
                effect.reads = shadow(rn, regs);
            } else {
                effect.reads = shadow(rn, regs);
                effect.writes = ALL;
            }
        }
        0b101 => {
            let load = word & (1 << 22) != 0;
            if load && !vector {
                effect.writes = gpr(rt) | gpr(rt2);
            }
            if matches!((word >> 23) & 3, 0b01 | 0b11) {
                effect.writes |= gpr(rn);
            }
        }
        _ => {
            let size = word >> 30;
            let opc = (word >> 22) & 3;
            let load = !vector && opc != 0 && !(size == 3 && opc == 2);
            if (word >> 24) & 3 == 1 {
                // 无符号立即数偏移。
                effect.writes = if load { gpr(rt) } else { 0 };
            } else if word & (1 << 21) == 0 {
                // 非缩放、后索引、非特权、前索引。
                effect.writes = if load { gpr(rt) } else { 0 };
                if matches!((word >> 10) & 3, 0b01 | 0b11) {
                    effect.writes |= gpr(rn);
                }
            } else {
                match (word >> 10) & 3 {
                    // 原子读改写与 LDAPR：Rt 收到旧值。
                    0b00 => effect.writes = if vector { ALL } else { gpr(rt) },
                    0b10 => {
                        effect.writes = if load { gpr(rt) } else { 0 };
                        effect.reads |= shadow(rm, regs);
                    }
                    _ => effect.writes = gpr(rt) | gpr(rn),
                }
            }
        }
    }
}
