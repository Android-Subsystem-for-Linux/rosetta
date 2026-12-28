//! ARM64 Advanced SIMD 结构访存（多结构 `LD1–LD4`/`ST1–ST4`、单 lane 与 `LD1R–LD4R` 复制）跨页编解码。
use crate::soft_mmu::{SoftMmuContext, SoftMmuStructureDesc};

enum StructureLayout {
    Multi {
        rt: usize,
        rpt: usize,
        selem: usize,
        datasize: usize,
        esize: usize,
    },
    SingleLane {
        rt: usize,
        selem: usize,
        esize: usize,
        lane: usize,
    },
    Replicate {
        rt: usize,
        selem: usize,
        datasize: usize,
        esize: usize,
    },
}

fn decode_structure_layout(word: u32) -> Option<StructureLayout> {
    let rt = (word & 31) as usize;
    let quad = (word & (1 << 30)) != 0;
    let datasize = if quad { 16 } else { 8 };
    let single = (word & (1 << 24)) != 0;
    let size = ((word >> 10) & 3) as usize;
    if !single {
        let (rpt, selem) = match (word >> 12) & 0xf {
            0b0000 => (1, 4),
            0b0010 => (4, 1),
            0b0100 => (1, 3),
            0b0110 => (3, 1),
            0b0111 => (1, 1),
            0b1000 => (1, 2),
            0b1010 => (2, 1),
            _ => return None,
        };
        let esize = 1usize << size;
        return Some(StructureLayout::Multi {
            rt,
            rpt,
            selem,
            datasize,
            esize,
        });
    }
    let opcode = ((word >> 13) & 7) as usize;
    let s = ((word >> 12) & 1) as usize;
    let r = ((word >> 21) & 1) as usize;
    let selem = (((opcode & 1) << 1) | r) + 1;
    let q_bit = usize::from(quad);
    match opcode >> 1 {
        0 => Some(StructureLayout::SingleLane {
            rt,
            selem,
            esize: 1,
            lane: (q_bit << 3) | (s << 2) | size,
        }),
        1 => Some(StructureLayout::SingleLane {
            rt,
            selem,
            esize: 2,
            lane: (q_bit << 2) | (s << 1) | (size >> 1),
        }),
        2 if size == 0 => Some(StructureLayout::SingleLane {
            rt,
            selem,
            esize: 4,
            lane: (q_bit << 1) | s,
        }),
        2 if size == 1 && s == 0 => Some(StructureLayout::SingleLane {
            rt,
            selem,
            esize: 8,
            lane: q_bit,
        }),
        3 => Some(StructureLayout::Replicate {
            rt,
            selem,
            datasize,
            esize: 1usize << size,
        }),
        _ => None,
    }
}

pub(super) fn apply_structure_load(
    ctx: &mut SoftMmuContext,
    desc: SoftMmuStructureDesc,
    bytes: &[u8],
) {
    let Some(layout) = decode_structure_layout(desc.word) else {
        return;
    };
    match layout {
        StructureLayout::Multi {
            rt,
            rpt,
            selem,
            datasize,
            esize,
        } => {
            let elements = datasize / esize;
            let mut off = 0usize;
            for r in 0..rpt {
                for s in 0..selem {
                    ctx.q[(rt + r + s) & 31].fill(0);
                }
                for e in 0..elements {
                    for s in 0..selem {
                        let reg = (rt + r + s) & 31;
                        let dst_off = e * esize;
                        ctx.q[reg][dst_off..dst_off + esize]
                            .copy_from_slice(&bytes[off..off + esize]);
                        off += esize;
                    }
                }
            }
        }
        StructureLayout::SingleLane {
            rt,
            selem,
            esize,
            lane,
        } => {
            let dst_off = lane * esize;
            for s in 0..selem {
                let reg = (rt + s) & 31;
                let src_off = s * esize;
                ctx.q[reg][dst_off..dst_off + esize]
                    .copy_from_slice(&bytes[src_off..src_off + esize]);
            }
        }
        StructureLayout::Replicate {
            rt,
            selem,
            datasize,
            esize,
        } => {
            let elements = datasize / esize;
            for s in 0..selem {
                let reg = (rt + s) & 31;
                ctx.q[reg].fill(0);
                let elem = &bytes[s * esize..(s + 1) * esize];
                for e in 0..elements {
                    ctx.q[reg][e * esize..(e + 1) * esize].copy_from_slice(elem);
                }
            }
        }
    }
}

pub(super) fn gather_structure_store(
    ctx: &SoftMmuContext,
    desc: SoftMmuStructureDesc,
    out: &mut [u8],
) {
    let Some(layout) = decode_structure_layout(desc.word) else {
        return;
    };
    match layout {
        StructureLayout::Multi {
            rt,
            rpt,
            selem,
            datasize,
            esize,
        } => {
            let elements = datasize / esize;
            let mut off = 0usize;
            for r in 0..rpt {
                for e in 0..elements {
                    for s in 0..selem {
                        let reg = (rt + r + s) & 31;
                        let src_off = e * esize;
                        out[off..off + esize]
                            .copy_from_slice(&ctx.q[reg][src_off..src_off + esize]);
                        off += esize;
                    }
                }
            }
        }
        StructureLayout::SingleLane {
            rt,
            selem,
            esize,
            lane,
        } => {
            let src_off = lane * esize;
            for s in 0..selem {
                let reg = (rt + s) & 31;
                let dst_off = s * esize;
                out[dst_off..dst_off + esize]
                    .copy_from_slice(&ctx.q[reg][src_off..src_off + esize]);
            }
        }
        StructureLayout::Replicate { .. } => {}
    }
}
