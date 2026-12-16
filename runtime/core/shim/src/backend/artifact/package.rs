//! 精简持久缓存包与零解码 L1 物化：不存储源码与展开恢复表，命中时跳过恢复表解码直接发布。
#![forbid(unsafe_code)]

use super::{Artifact, ExitSlot, GuestPcRelocation};
use crate::{
    source::{Isa, Source},
    target::Target,
};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct CompactRelocation {
    offset: u32,
    delta: i64,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct CompactExitSlot {
    offset: u32,
    pc_delta: i64,
    vacant: Option<u32>,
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
}

fn checked_delta(origin: u64, pc: u64) -> Option<i64> {
    i64::try_from(i128::from(pc) - i128::from(origin)).ok()
}

impl CachedPackage {
    /// 消费已编译产物与已编码恢复表构造磁盘包，避免复制机器码和恢复表。
    pub(crate) fn from_compiled(artifact: Artifact, recovery: Box<[u8]>) -> Option<Self> {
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
                Some(CompactExitSlot {
                    offset: slot.offset,
                    pc_delta: checked_delta(entry, slot.pc)?,
                    vacant: slot.vacant,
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
            let exit_slot = ExitSlot {
                offset: slot.offset,
                pc,
                vacant: slot.vacant,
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::{Compiler, RecoveryTable},
        recovery::Pc,
        target::{A64Features, X64AddressWidth},
    };

    fn target() -> Target {
        let features = A64Features::new(false, false);
        Target::new(features, features)
            .unwrap()
            .with_x64_address_width(X64AddressWidth::Bits48)
    }

    fn a64_artifact() -> Artifact {
        let mut words = vec![0xd503_201fu32; 8];
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap()
    }

    fn package_from(artifact: &Artifact) -> CachedPackage {
        let recovery = artifact.encode_recovery().unwrap();
        CachedPackage::from_compiled(artifact.clone(), recovery).unwrap()
    }

    #[test]
    fn cached_package_round_trips_and_rebases_without_decoding_recovery() {
        let artifact = a64_artifact();
        let bytes = package_from(&artifact).to_bytes().unwrap();
        let source =
            Source::new(Isa::A64, 0x9000, artifact.source().segments()[0].bytes()).unwrap();
        let rebased = CachedPackage::from_bytes(&bytes)
            .unwrap()
            .materialize(0x9000, source.clone(), Vec::new(), target())
            .unwrap();
        assert_eq!(rebased.code, artifact.code());
        assert_eq!(rebased.source, source);
        assert_eq!(rebased.entry, 0x9000);
        assert_eq!(rebased.target, target());
        assert_eq!(rebased.deferred, Vec::<u64>::new());
        assert_eq!(rebased.chain_offset, artifact.chain_offset());
        assert_eq!(rebased.exit_slots.len(), artifact.exit_slots().len());
        let table = RecoveryTable::decode(rebased.entry, &rebased.recovery).unwrap();
        assert!(
            table
                .state_points()
                .iter()
                .all(|point| !matches!(point.pc, Pc::Guest(pc) if pc < 0x9000))
        );
        let unaligned =
            Source::new(Isa::A64, 0x9004, artifact.source().segments()[0].bytes()).unwrap();
        assert_eq!(
            CachedPackage::from_bytes(&bytes)
                .unwrap()
                .materialize(0x9004, unaligned, Vec::new(), target())
                .err(),
            Some("cached package cannot rebase")
        );
    }

    #[test]
    fn cached_package_patches_relocations_and_validates_structure() {
        let mut words = vec![0xd503_201fu32; 8];
        words.push(0x1400_0400);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let artifact =
            Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap();
        let raw = package_from(&artifact).to_bytes().unwrap();
        let source =
            Source::new(Isa::A64, 0x9000, artifact.source().segments()[0].bytes()).unwrap();
        let rebased = CachedPackage::from_bytes(&raw)
            .unwrap()
            .materialize(0x9000, source, Vec::new(), target())
            .unwrap();
        assert_ne!(rebased.code, artifact.code());

        let base = package_from(&a64_artifact());
        let src = a64_artifact().source().clone();

        let mut bad_chain = base.clone();
        bad_chain.chain_offset = Some(bad_chain.code.len() as u32);
        assert_eq!(
            bad_chain
                .materialize(0x1000, src.clone(), Vec::new(), target())
                .err(),
            Some("invalid cached chain offset")
        );

        let mut bad_resume_oob = base.clone();
        bad_resume_oob
            .atomic_resumes
            .push((0, bad_resume_oob.code.len() as u32));
        assert_eq!(
            bad_resume_oob
                .materialize(0x1000, src.clone(), Vec::new(), target())
                .err(),
            Some("invalid cached atomic resume")
        );

        let mut bad_resume_align = base.clone();
        bad_resume_align.atomic_resumes.push((0, 2));
        assert_eq!(
            bad_resume_align
                .materialize(0x1000, src.clone(), Vec::new(), target())
                .err(),
            Some("invalid cached atomic resume")
        );

        let mut bad_resume_order = base;
        bad_resume_order.atomic_resumes = vec![(4, 0), (4, 4)];
        assert_eq!(
            bad_resume_order
                .materialize(0x1000, src, Vec::new(), target())
                .err(),
            Some("invalid cached atomic resume")
        );
    }

    #[test]
    fn x64_atomic_resumes_round_trip_and_rebase_through_cached_package() {
        // 8 个 NOP + lock xadd [rax], rcx + ret，确保产出非空 atomic_resumes 且 code 偏移 > layouts.len()。
        let mut bytes = vec![0x90; 8];
        bytes.extend_from_slice(&[0xf0, 0x48, 0x0f, 0xc1, 0x08, 0xc3]);
        let artifact = Compiler::compile(
            Source::new(Isa::X64, 0x1000, bytes.clone()).unwrap(),
            target(),
        )
        .unwrap();
        assert!(
            !artifact.atomic_resumes().is_empty(),
            "lock xadd should emit an atomic resume point"
        );
        let raw = package_from(&artifact).to_bytes().unwrap();
        let shifted = Source::new(Isa::X64, 0x9000, bytes).unwrap();
        let rebased = CachedPackage::from_bytes(&raw)
            .unwrap()
            .materialize(0x9000, shifted, Vec::new(), target())
            .unwrap();
        assert_eq!(
            rebased.atomic_resumes.len(),
            artifact.atomic_resumes().len()
        );
        for (&(orig_pc, orig_off), &(new_pc, new_off)) in artifact
            .atomic_resumes()
            .iter()
            .zip(rebased.atomic_resumes.iter())
        {
            assert_eq!(new_pc, orig_pc + 0x8000);
            assert_eq!(new_off, orig_off);
        }
        let table = RecoveryTable::decode(rebased.entry, &rebased.recovery).unwrap();
        assert!(table.layouts().iter().any(|l| {
            l.complete_atomic
                .as_deref()
                .is_some_and(|a| a.pc >= 0x9000 && a.next_pc > a.pc)
        }));
    }
}
