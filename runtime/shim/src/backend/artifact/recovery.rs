//! 紧凑编码的冷恢复表：L1 驻留态只保留单块字节切片，仅在故障或中断时按需解码。
#![forbid(unsafe_code)]

use super::StatePoint;
use crate::{
    recovery::{Layout, NativeState, Pc, RecoveryError},
    source::Isa,
    state::Frame,
    target::Target,
};

/// 单个产物解码后的恢复表；只存在冷路径与小容量线程内 LRU 缓存。
pub struct RecoveryTable {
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
enum CompactPc {
    Guest(i64),
    Target,
    TargetRegister(u8),
    TargetConstant(i64),
    TargetHome(u8),
    Exit,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactPoint {
    gap: u32,
    len: u32,
    pc: CompactPc,
    layout: u32,
    memory: bool,
    clear_vectors: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactPayload<'a> {
    points: Vec<CompactPoint>,
    layouts: std::borrow::Cow<'a, [Layout]>,
}

impl RecoveryTable {
    /// 将恢复点与布局按入口 PC 和代码偏移差分后编码为紧凑字节切片。
    pub(crate) fn encode(
        entry: u64,
        points: &[StatePoint],
        layouts: &[Layout],
    ) -> Result<Box<[u8]>, postcard::Error> {
        let mut compact = Vec::with_capacity(points.len());
        let mut previous_end = 0u32;
        for point in points {
            let gap = point.start.saturating_sub(previous_end);
            let len = point.end.saturating_sub(point.start);
            previous_end = point.end;
            let pc = match point.pc {
                Pc::Guest(pc) => CompactPc::Guest(pc.wrapping_sub(entry) as i64),
                Pc::Target => CompactPc::Target,
                Pc::TargetRegister(register) => CompactPc::TargetRegister(register),
                Pc::TargetConstant(pc) => CompactPc::TargetConstant(pc.wrapping_sub(entry) as i64),
                Pc::TargetHome(register) => CompactPc::TargetHome(register),
                Pc::Exit => CompactPc::Exit,
            };
            compact.push(CompactPoint {
                gap,
                len,
                pc,
                layout: point.layout,
                memory: point.memory,
                clear_vectors: point.clear_vectors,
            });
        }
        let payload = CompactPayload {
            points: compact,
            layouts: std::borrow::Cow::Borrowed(layouts),
        };
        Ok(postcard::to_stdvec(&payload)?.into_boxed_slice())
    }

    /// 按同一入口 PC 还原恢复点与布局。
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
    pub(crate) fn decode(entry: u64, bytes: &[u8]) -> Result<Self, RecoveryError> {
        let payload: CompactPayload<'_> =
            postcard::from_bytes(bytes).map_err(|_| RecoveryError::Encoding)?;
        let mut points = Vec::with_capacity(payload.points.len());
        let mut previous_end = 0u32;
        for point in payload.points {
            let start = previous_end
                .checked_add(point.gap)
                .ok_or(RecoveryError::Encoding)?;
            let end = start
                .checked_add(point.len)
                .ok_or(RecoveryError::Encoding)?;
            previous_end = end;
            let pc = match point.pc {
                CompactPc::Guest(delta) => Pc::Guest(entry.wrapping_add(delta as u64)),
                CompactPc::Target => Pc::Target,
                CompactPc::TargetRegister(register) => Pc::TargetRegister(register),
                CompactPc::TargetConstant(delta) => {
                    Pc::TargetConstant(entry.wrapping_add(delta as u64))
                }
                CompactPc::TargetHome(register) => Pc::TargetHome(register),
                CompactPc::Exit => Pc::Exit,
            };
            points.push(StatePoint {
                start,
                end,
                pc,
                layout: point.layout,
                memory: point.memory,
                clear_vectors: point.clear_vectors,
            });
        }
        Ok(Self {
            points,
            layouts: payload.layouts.into_owned(),
        })
    }

    #[cfg(test)]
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
mod tests {
    use super::*;
    use crate::{backend::Compiler, source::Source, target::A64Features};

    #[test]
    fn compact_recovery_round_trips_all_points_and_layouts() {
        let features = A64Features::new(false, false);
        let target = Target::new(features, features).unwrap();
        let words = [0x9100_0400u32, 0xb940_0020, 0x8b01_0000, 0xd65f_03c0];
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0x55_1000_2000, bytes).unwrap(),
            target,
        )
        .unwrap();
        let encoded = artifact.encode_recovery().unwrap();
        let decoded = RecoveryTable::decode(artifact.entry(), &encoded).unwrap();
        assert_eq!(decoded.state_points(), artifact.state_points());
        assert_eq!(decoded.layouts(), artifact.layouts());
        let saved = Frame::new(Isa::A64);
        let native = NativeState {
            gpr: [0; 31],
            sp: 0,
            pc: 0,
            flags: 0,
            q: [[0; 16]; 32],
            fpcr: 0,
            fpsr: 0,
            syndrome: None,
        };
        for point in artifact.state_points() {
            let expected = artifact
                .recover(point.start, &native, &saved, point.memory)
                .unwrap();
            let (actual, memory) = decoded
                .recover(Isa::A64, target, point.start, &native, &saved, point.memory)
                .unwrap();
            assert_eq!(actual, expected);
            assert_eq!(memory, point.memory);
        }
    }
}
