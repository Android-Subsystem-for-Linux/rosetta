//! 精简持久缓存包与零解码 L1 物化：不存储源码与展开恢复表，命中时跳过恢复表解码直接发布。
#![forbid(unsafe_code)]

use super::{Artifact, ExitSlot, ExitSlotKind, GuestPcRelocation, compact_layout::checked_delta};
use crate::{
    source::{Isa, Source},
    state::Frame,
    target::Target,
};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct CompactRelocation {
    offset: u32,
    delta: i64,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
enum CompactExitSlotKind {
    Branch { vacant: u32 },
    Call { vacant: u32 },
    Data,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct CompactExitSlot {
    offset: u32,
    pc_delta: i64,
    kind: CompactExitSlotKind,
    isa: Isa,
}

/// 持久磁盘缓存中的精简净载荷：以编译入口 `entry` 为基准，所有重定位、出口槽与原子续点均按
/// 相对偏移存储；`recovery` 直接复用位置无关的 `CompactPayload`。
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedPackage {
    isa: Isa,
    entry: u64,
    rebase_safe: bool,
    /// 各源码段相对 `entry` 的有符号起始偏移与字节长，供预扫描快路径精确核对。
    source_segments: Vec<(i64, u32)>,
    /// 各 deferred 目标 PC 相对 `entry` 的有符号偏移。
    deferred_deltas: Vec<i64>,
    #[serde(with = "crate::source::bytes")]
    code: Vec<u8>,
    #[serde(with = "crate::source::bytes")]
    recovery: Box<[u8]>,
    chain_offset: Option<u32>,
    atomic_resumes: Vec<(i64, u32)>,
    guest_pc_relocations: Vec<CompactRelocation>,
    exit_slots: Vec<CompactExitSlot>,
    x64_features: u8,
    has_a64_exclusive: bool,
}

/// 校验并完成重定位的缓存命中产物，直接送入 `Arena` 构造 `Executable`，全程不解码恢复表。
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
pub(crate) struct MaterializedPackage {
    pub entry: u64,
    pub source: Source,
    pub deferred: Vec<u64>,
    pub target: Target,
    pub code: Vec<u8>,
    pub recovery: Box<[u8]>,
    pub chain_offset: Option<u32>,
    pub atomic_resumes: Vec<(u64, u32)>,
    pub exit_slots: Vec<ExitSlot>,
    pub x64_features: u8,
    pub has_a64_exclusive: bool,
}

impl CachedPackage {
    /// 消费已编译产物与已编码恢复表构造磁盘包，避免复制机器码和恢复表。
    pub(crate) fn from_compiled(artifact: Artifact, recovery: Box<[u8]>) -> Option<Self> {
        if artifact.has_soft_mmu {
            return None;
        }
        let entry = artifact.entry;
        let isa = artifact.source.isa();
        let source_segments = artifact
            .source
            .segments()
            .iter()
            .map(|seg| {
                let delta = checked_delta(entry, seg.start())?;
                let len = u32::try_from(seg.bytes().len()).ok()?;
                Some((delta, len))
            })
            .collect::<Option<Vec<_>>>()?;
        let deferred_deltas = artifact
            .deferred
            .iter()
            .map(|&pc| checked_delta(entry, pc))
            .collect::<Option<Vec<_>>>()?;
        let atomic_resumes = artifact
            .atomic_resumes
            .into_iter()
            .map(|(pc, offset)| Some((checked_delta(entry, pc)?, offset)))
            .collect::<Option<Vec<_>>>()?;
        let guest_pc_relocations = artifact
            .guest_pc_relocations
            .into_iter()
            .map(|rel| {
                Some(CompactRelocation {
                    offset: rel.offset,
                    delta: checked_delta(entry, rel.value)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let exit_slots = artifact
            .exit_slots
            .into_iter()
            .map(|slot| {
                let kind = match slot.kind {
                    ExitSlotKind::Branch { vacant } => CompactExitSlotKind::Branch { vacant },
                    ExitSlotKind::Call { vacant } => CompactExitSlotKind::Call { vacant },
                    ExitSlotKind::Data => CompactExitSlotKind::Data,
                };
                Some(CompactExitSlot {
                    offset: slot.offset,
                    pc_delta: checked_delta(entry, slot.pc)?,
                    kind,
                    isa: slot.isa,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            isa,
            entry,
            rebase_safe: artifact.rebase_safe,
            source_segments,
            deferred_deltas,
            code: artifact.code,
            recovery,
            chain_offset: artifact.chain_offset,
            atomic_resumes,
            guest_pc_relocations,
            exit_slots,
            x64_features: artifact.x64_features,
            has_a64_exclusive: artifact.has_a64_exclusive,
        })
    }

    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(dead_code, reason = "consumed by the A64 Linux/Android runtime")
    )]
    pub(crate) fn isa(&self) -> Isa {
        self.isa
    }

    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(dead_code, reason = "consumed by the A64 Linux/Android runtime")
    )]
    pub(crate) fn source_segments(&self) -> &[(i64, u32)] {
        &self.source_segments
    }

    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(dead_code, reason = "consumed by the A64 Linux/Android runtime")
    )]
    pub(crate) fn deferred_deltas(&self) -> &[i64] {
        &self.deferred_deltas
    }

    pub(crate) fn to_bytes(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_stdvec(self)
    }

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
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        postcard::from_bytes(bytes).map_err(|_| "invalid cached package encoding")
    }

    /// 执行全部 5 项安全校验并在跨页命中时原地重定位，直接产出可发布进 L1 的 `MaterializedPackage`。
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
    pub(crate) fn materialize(
        mut self,
        entry: u64,
        source: Source,
        deferred: Vec<u64>,
        target: Target,
    ) -> Result<MaterializedPackage, &'static str> {
        if self.code.is_empty() || !self.code.len().is_multiple_of(4) {
            return Err("invalid cached code");
        }
        if (self.x64_features & !(Frame::X64_FEATURE_YMM | Frame::X64_FEATURE_X87)) != 0 {
            return Err("invalid cached x64 features");
        }
        if self
            .chain_offset
            .is_some_and(|offset| !offset.is_multiple_of(4) || offset as usize >= self.code.len())
        {
            return Err("invalid cached chain offset");
        }
        let delta = i128::from(entry) - i128::from(self.entry);
        if delta != 0 && (!self.rebase_safe || delta % 4096 != 0) {
            return Err("cached package cannot rebase");
        }

        let mut atomic_resumes = Vec::with_capacity(self.atomic_resumes.len());
        let mut previous_pc = None;
        for (pc_delta, offset) in self.atomic_resumes {
            let pc = entry
                .checked_add_signed(pc_delta)
                .ok_or("cached atomic resume overflow")?;
            if previous_pc.is_some_and(|previous| pc <= previous)
                || !offset.is_multiple_of(4)
                || offset as usize >= self.code.len()
            {
                return Err("invalid cached atomic resume");
            }
            previous_pc = Some(pc);
            atomic_resumes.push((pc, offset));
        }

        // 先全量校验全部重定位指令序列，再按需原地改写，避免半截修补。
        let mut relocations = Vec::with_capacity(self.guest_pc_relocations.len());
        for rel in self.guest_pc_relocations {
            let original = self
                .entry
                .checked_add_signed(rel.delta)
                .ok_or("cached relocation origin overflow")?;
            let relocation = GuestPcRelocation {
                offset: rel.offset,
                value: original,
            };
            if !relocation.validate(&self.code) {
                return Err("invalid guest PC relocation");
            }
            let patched = entry
                .checked_add_signed(rel.delta)
                .ok_or("cached relocation target overflow")?;
            relocations.push((relocation, patched));
        }
        if delta != 0 {
            for (relocation, patched) in relocations {
                relocation
                    .patch(&mut self.code, patched)
                    .ok_or("cached relocation cannot patch")?;
            }
        }

        let mut exit_slots = Vec::with_capacity(self.exit_slots.len());
        for slot in self.exit_slots {
            let pc = entry
                .checked_add_signed(slot.pc_delta)
                .ok_or("cached exit slot overflow")?;
            let kind = match slot.kind {
                CompactExitSlotKind::Branch { vacant } => ExitSlotKind::Branch { vacant },
                CompactExitSlotKind::Call { vacant } => ExitSlotKind::Call { vacant },
                CompactExitSlotKind::Data => ExitSlotKind::Data,
            };
            let exit_slot = ExitSlot {
                offset: slot.offset,
                pc,
                kind,
                isa: slot.isa,
            };
            if !exit_slot.validate(&self.code) {
                return Err("invalid cached exit slot");
            }
            exit_slots.push(exit_slot);
        }

        Ok(MaterializedPackage {
            entry,
            source,
            deferred,
            target,
            code: self.code,
            recovery: self.recovery,
            chain_offset: self.chain_offset,
            atomic_resumes,
            exit_slots,
            x64_features: self.x64_features,
            has_a64_exclusive: self.has_a64_exclusive,
        })
    }
}

#[cfg(test)]
mod tests;
