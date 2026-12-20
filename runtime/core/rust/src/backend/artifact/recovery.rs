//! 紧凑编码的位置无关冷恢复表：L1 驻留态与持久缓存共用同一份字节切片，
//! 仅在故障或中断时按当前入口 PC 按需解码。
#![forbid(unsafe_code)]

use super::{
    StatePoint,
    compact_layout::{
        decode_layout, decode_pc, encode_layout, encode_pc, zigzag_decode, zigzag_encode,
    },
};
use crate::{
    recovery::{Layout, NativeState, Pc, RecoveryError},
    source::Isa,
    state::Frame,
    target::Target,
};

const PC_GUEST_PLUS_4: u8 = 0;
const PC_GUEST_DELTA: u8 = 1;
const PC_TARGET: u8 = 2;
const PC_TARGET_REGISTER: u8 = 3;
const PC_TARGET_CONSTANT: u8 = 4;
const PC_TARGET_HOME: u8 = 5;
const PC_EXIT: u8 = 6;
const FLAG_HAS_GAP: u8 = 1 << 3;
const FLAG_MEMORY: u8 = 1 << 4;
const FLAG_HAS_CLEAR_VECTORS: u8 = 1 << 5;
const LAYOUT_SAME: u8 = 0 << 6;
const LAYOUT_INC: u8 = 1 << 6;
const LAYOUT_ZERO: u8 = 2 << 6;
const LAYOUT_DELTA: u8 = 3 << 6;

/// 单个产物解码后的恢复表；只存在冷路径与小容量线程内 LRU 缓存。
pub struct RecoveryTable {
    #[cfg_attr(
        all(
            not(test),
            not(feature = "emission"),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(dead_code, reason = "consumed by the A64 Linux/Android runtime")
    )]
    points: Vec<StatePoint>,
    #[cfg_attr(
        all(
            not(test),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(dead_code, reason = "consumed by the A64 Linux/Android runtime")
    )]
    layouts: Vec<Layout>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactPayload {
    point_count: u32,
    #[serde(with = "crate::source::bytes")]
    points: Vec<u8>,
    layouts: Vec<Layout>,
}

fn write_u32_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn write_i64_varint(out: &mut Vec<u8>, value: i64) {
    let mut zigzag = zigzag_encode(value);
    while zigzag >= 0x80 {
        out.push((zigzag as u8) | 0x80);
        zigzag >>= 7;
    }
    out.push(zigzag as u8);
}

fn read_byte(cursor: &mut &[u8]) -> Result<u8, RecoveryError> {
    let (&byte, rest) = cursor.split_first().ok_or(RecoveryError::Encoding)?;
    *cursor = rest;
    Ok(byte)
}

fn read_u32_varint(cursor: &mut &[u8]) -> Result<u32, RecoveryError> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let byte = read_byte(cursor)?;
        if shift == 28 && byte >= 0x10 {
            return Err(RecoveryError::Encoding);
        }
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(RecoveryError::Encoding)
}

fn read_i64_varint(cursor: &mut &[u8]) -> Result<i64, RecoveryError> {
    let mut zigzag = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = read_byte(cursor)?;
        if shift == 63 && byte > 1 {
            return Err(RecoveryError::Encoding);
        }
        zigzag |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(zigzag_decode(zigzag));
        }
    }
    Err(RecoveryError::Encoding)
}

fn encode_points(entry: u64, points: &[StatePoint]) -> Result<Vec<u8>, RecoveryError> {
    let mut out = Vec::with_capacity(points.len() * 3);
    let mut previous_end_words = 0u32;
    let mut previous_guest_pc = entry;
    let mut previous_layout = 0u32;
    for point in points {
        debug_assert!(point.start.is_multiple_of(4) && point.end.is_multiple_of(4));
        let start_words = point.start / 4;
        let end_words = point.end / 4;
        let gap_words = start_words.saturating_sub(previous_end_words);
        let len_words = end_words.saturating_sub(start_words);
        previous_end_words = end_words;

        let mut flags = 0u8;
        let mut guest_delta = None;
        let mut target_reg = None;
        match point.pc {
            Pc::Guest(pc) => {
                let delta = encode_pc(previous_guest_pc, pc)?;
                previous_guest_pc = pc;
                if delta == 4 {
                    flags |= PC_GUEST_PLUS_4;
                } else {
                    flags |= PC_GUEST_DELTA;
                    guest_delta = Some(delta);
                }
            }
            Pc::Target => flags |= PC_TARGET,
            Pc::TargetRegister(reg) => {
                flags |= PC_TARGET_REGISTER;
                target_reg = Some(reg);
            }
            Pc::TargetConstant(pc) => {
                flags |= PC_TARGET_CONSTANT;
                guest_delta = Some(encode_pc(entry, pc)?);
            }
            Pc::TargetHome(reg) => {
                flags |= PC_TARGET_HOME;
                target_reg = Some(reg);
            }
            Pc::Exit => flags |= PC_EXIT,
        }
        if gap_words != 0 {
            flags |= FLAG_HAS_GAP;
        }
        if point.memory {
            flags |= FLAG_MEMORY;
        }
        if point.clear_vectors != 0 {
            flags |= FLAG_HAS_CLEAR_VECTORS;
        }
        let layout_delta = if point.layout == previous_layout {
            flags |= LAYOUT_SAME;
            None
        } else if point.layout == previous_layout.wrapping_add(1) {
            flags |= LAYOUT_INC;
            None
        } else if point.layout == 0 {
            flags |= LAYOUT_ZERO;
            None
        } else {
            flags |= LAYOUT_DELTA;
            Some(i64::from(point.layout) - i64::from(previous_layout))
        };
        previous_layout = point.layout;

        out.push(flags);
        if gap_words != 0 {
            write_u32_varint(&mut out, gap_words);
        }
        write_u32_varint(&mut out, len_words);
        if let Some(delta) = guest_delta {
            write_i64_varint(&mut out, delta);
        } else if let Some(reg) = target_reg {
            out.push(reg);
        }
        if let Some(delta) = layout_delta {
            write_i64_varint(&mut out, delta);
        }
        if point.clear_vectors != 0 {
            write_u32_varint(&mut out, point.clear_vectors);
        }
    }
    Ok(out)
}

fn decode_points(
    entry: u64,
    point_count: u32,
    mut cursor: &[u8],
    layout_count: usize,
) -> Result<Vec<StatePoint>, RecoveryError> {
    let count = usize::try_from(point_count).map_err(|_| RecoveryError::Encoding)?;
    if count > cursor.len() / 2 {
        return Err(RecoveryError::Encoding);
    }
    let mut points = Vec::with_capacity(count);
    let mut previous_end_words = 0u32;
    let mut previous_guest_pc = entry;
    let mut previous_layout = 0u32;
    for _ in 0..count {
        let flags = read_byte(&mut cursor)?;
        let gap_words = if flags & FLAG_HAS_GAP != 0 {
            read_u32_varint(&mut cursor)?
        } else {
            0
        };
        let len_words = read_u32_varint(&mut cursor)?;
        if len_words == 0 {
            return Err(RecoveryError::Encoding);
        }
        let start_words = previous_end_words
            .checked_add(gap_words)
            .ok_or(RecoveryError::Encoding)?;
        let end_words = start_words
            .checked_add(len_words)
            .ok_or(RecoveryError::Encoding)?;
        let start = start_words.checked_mul(4).ok_or(RecoveryError::Encoding)?;
        let end = end_words.checked_mul(4).ok_or(RecoveryError::Encoding)?;
        previous_end_words = end_words;

        let pc = match flags & 0x07 {
            PC_GUEST_PLUS_4 => {
                previous_guest_pc = decode_pc(previous_guest_pc, 4)?;
                Pc::Guest(previous_guest_pc)
            }
            PC_GUEST_DELTA => {
                let delta = read_i64_varint(&mut cursor)?;
                previous_guest_pc = decode_pc(previous_guest_pc, delta)?;
                Pc::Guest(previous_guest_pc)
            }
            PC_TARGET => Pc::Target,
            PC_TARGET_REGISTER => Pc::TargetRegister(read_byte(&mut cursor)?),
            PC_TARGET_CONSTANT => {
                let delta = read_i64_varint(&mut cursor)?;
                Pc::TargetConstant(decode_pc(entry, delta)?)
            }
            PC_TARGET_HOME => Pc::TargetHome(read_byte(&mut cursor)?),
            PC_EXIT => Pc::Exit,
            _ => return Err(RecoveryError::Encoding),
        };
        let layout = match flags & 0xc0 {
            LAYOUT_SAME => previous_layout,
            LAYOUT_INC => previous_layout
                .checked_add(1)
                .ok_or(RecoveryError::Encoding)?,
            LAYOUT_ZERO => 0,
            LAYOUT_DELTA => {
                let delta = read_i64_varint(&mut cursor)?;
                let next = i64::from(previous_layout)
                    .checked_add(delta)
                    .ok_or(RecoveryError::Encoding)?;
                u32::try_from(next).map_err(|_| RecoveryError::Encoding)?
            }
            _ => unreachable!(),
        };
        if layout as usize >= layout_count {
            return Err(RecoveryError::Encoding);
        }
        previous_layout = layout;

        let clear_vectors = if flags & FLAG_HAS_CLEAR_VECTORS != 0 {
            read_u32_varint(&mut cursor)?
        } else {
            0
        };
        points.push(StatePoint {
            start,
            end,
            pc,
            layout,
            memory: flags & FLAG_MEMORY != 0,
            clear_vectors,
        });
    }
    if !cursor.is_empty() {
        return Err(RecoveryError::Encoding);
    }
    Ok(points)
}

impl RecoveryTable {
    /// 将恢复点与布局按入口 PC 和代码偏移差分后编码为位置无关紧凑字节切片。
    pub(crate) fn encode(
        entry: u64,
        points: &[StatePoint],
        layouts: &[Layout],
    ) -> Result<Box<[u8]>, RecoveryError> {
        let payload = CompactPayload {
            point_count: u32::try_from(points.len()).map_err(|_| RecoveryError::Encoding)?,
            points: encode_points(entry, points)?,
            layouts: layouts
                .iter()
                .map(|layout| encode_layout(entry, layout))
                .collect::<Result<Vec<_>, _>>()?,
        };
        postcard::to_stdvec(&payload)
            .map(Vec::into_boxed_slice)
            .map_err(|_| RecoveryError::Encoding)
    }

    /// 按当前入口 PC 还原恢复点与布局；跨页重定位后直接以新入口 PC 解码即可。
    #[cfg_attr(
        all(
            not(test),
            not(feature = "emission"),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(dead_code, reason = "consumed by the A64 Linux/Android runtime")
    )]
    pub(crate) fn decode(entry: u64, bytes: &[u8]) -> Result<Self, RecoveryError> {
        let payload: CompactPayload =
            postcard::from_bytes(bytes).map_err(|_| RecoveryError::Encoding)?;
        let layouts = payload
            .layouts
            .into_iter()
            .map(|layout| decode_layout(entry, layout))
            .collect::<Result<Vec<_>, _>>()?;
        let points = decode_points(entry, payload.point_count, &payload.points, layouts.len())?;
        Ok(Self { points, layouts })
    }

    #[cfg(any(test, feature = "emission"))]
    pub(crate) fn state_points(&self) -> &[StatePoint] {
        &self.points
    }

    #[cfg(test)]
    pub(crate) fn layouts(&self) -> &[Layout] {
        &self.layouts
    }

    /// 恢复故障或中断点的 guest 状态，同时返回该点是否为 guest 访存指令。
    #[cfg_attr(
        all(
            not(test),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(dead_code, reason = "consumed by the A64 Linux/Android runtime")
    )]
    pub(crate) fn recover(
        &self,
        isa: Isa,
        target: Target,
        offset: u32,
        native: &NativeState,
        saved: &Frame,
        memory_fault: bool,
    ) -> Result<(Frame, bool), RecoveryError> {
        Self::recover_from(
            &self.points,
            &self.layouts,
            isa,
            target,
            offset,
            native,
            saved,
            memory_fault,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared cold recovery core for Artifact and decoded RecoveryTable"
    )]
    pub(super) fn recover_from(
        points: &[StatePoint],
        layouts: &[Layout],
        isa: Isa,
        target: Target,
        offset: u32,
        native: &NativeState,
        saved: &Frame,
        memory_fault: bool,
    ) -> Result<(Frame, bool), RecoveryError> {
        if saved.isa() != isa {
            return Err(RecoveryError::Isa);
        }
        let index = points
            .partition_point(|point| point.start <= offset)
            .checked_sub(1)
            .ok_or(RecoveryError::Pc)?;
        let point = &points[index];
        if offset >= point.end {
            return Err(RecoveryError::Pc);
        }
        let layout = layouts
            .get(point.layout as usize)
            .ok_or(RecoveryError::Encoding)?;
        let mut result = layout.recover(point.pc, native, saved, target)?;
        let mut clear = point.clear_vectors;
        while clear != 0 {
            let index = clear.trailing_zeros() as usize;
            result.q[index].fill(0);
            clear &= clear - 1;
        }
        if memory_fault
            && point.memory
            && let Some(register) = layout.fault_flags
        {
            result.flags = *native
                .gpr
                .get(usize::from(register))
                .ok_or(RecoveryError::Register)?;
            result.deferred = saved.deferred;
            result
                .materialize_flags()
                .map_err(|_| RecoveryError::Flags)?;
        }
        Ok((result, point.memory))
    }
}

#[cfg(test)]
mod tests;
