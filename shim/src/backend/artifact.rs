//! 不可变机器码、来源与精确恢复记录；不持有执行映射。

use crate::{
    recovery::{Layout, NativeState, Pc, RecoveryError},
    source::Source,
    state::Frame,
    target::Target,
};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StatePoint {
    pub start: u32,
    pub end: u32,
    pub pc: Pc,
    pub layout: u32,
    /// 只标记真正的 guest 访存指令，不包含读取内部状态帧的前导代码。
    pub memory: bool,
    /// VEX128 等操作在该 PC 已承诺清零的 Frame.q 槽位。
    pub clear_vectors: u32,
}

/// 随产物重定位的 guest PC 派生常数：offset 处是 MOVZ，其后依次是 [`PcEncoding::shifts`]
/// 各半字的 MOVK。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestPcRelocation {
    pub offset: u32,
    pub value: u64,
    pub encoding: PcEncoding,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcEncoding {
    Address,
    /// 跳转表根槽的字节偏移。
    RootSlot,
    /// 该 ISA 跳转表叶槽的字节偏移。
    LeafSlot(crate::source::Isa),
}

impl PcEncoding {
    /// None 表示 pc 超出跳转表范围，槽偏移没有意义。
    pub(super) fn encode(self, pc: u64) -> Option<u64> {
        use crate::state::JumpLayout;
        match self {
            Self::Address => Some(pc),
            _ if pc >> JumpLayout::GUEST_BITS != 0 => None,
            Self::RootSlot => Some(JumpLayout::root_index(pc) as u64 * 8),
            Self::LeafSlot(isa) => Some(JumpLayout::leaf_index(isa, pc) as u64 * 8),
        }
    }

    /// MOVZ 之后由 MOVK 装载的半字位移。地址只装非零半字（同 `Compiler::movz_constant`），
    /// 重定位后需要新半字时放弃；槽偏移不超过 2^23，固定两条，任何重定位都放得下。
    pub(super) fn shifts(self, value: u64) -> impl Iterator<Item = u32> {
        let fixed = self != Self::Address;
        [16, 32, 48].into_iter().filter(move |&shift| {
            if fixed {
                shift == 16
            } else {
                (value >> shift) & 0xffff != 0
            }
        })
    }
}

impl GuestPcRelocation {
    /// 序列中每条指令的字节偏移与所装载半字的位移。
    fn words(&self) -> Option<impl Iterator<Item = (usize, u32)>> {
        let value = self.encoding.encode(self.value)?;
        let first = self.offset as usize;
        Some(
            std::iter::once((first, 0)).chain(
                self.encoding
                    .shifts(value)
                    .enumerate()
                    .map(move |(index, shift)| (first + 4 * (index + 1), shift)),
            ),
        )
    }

    /// 64 位 MOVZ（hw=0）或给定半字的 MOVK，立即数等于 value 对应半字。
    fn matches(word: u32, shift: u32, value: u64) -> bool {
        let opcode = if shift == 0 { 0xd280_0000 } else { 0xf280_0000 };
        word & 0xffe0_0000 == opcode | ((shift / 16) << 21)
            && (word >> 5) & 0xffff == ((value >> shift) & 0xffff) as u32
    }

    fn validate(&self, code: &[u8]) -> bool {
        let (Some(words), Some(value)) = (self.words(), self.encoding.encode(self.value)) else {
            return false;
        };
        if !self.offset.is_multiple_of(4) {
            return false;
        }
        let mut register = None;
        for (offset, shift) in words {
            let Some(word) = code.get(offset..offset + 4) else {
                return false;
            };
            let word = u32::from_le_bytes(word.try_into().expect("four bytes"));
            if !Self::matches(word, shift, value) || *register.get_or_insert(word & 31) != word & 31
            {
                return false;
            }
        }
        true
    }

    /// 把序列改写为 pc 的编码值；新值需要原序列没有的半字时返回 None。
    fn patch(&self, code: &mut [u8], pc: u64) -> Option<()> {
        let value = self.encoding.encode(pc)?;
        let mut covered = 0xffff_u64;
        for (offset, shift) in self.words()? {
            let bytes = code.get_mut(offset..offset + 4)?;
            let word = u32::from_le_bytes(bytes.try_into().ok()?);
            let word = (word & !(0xffff << 5)) | ((((value >> shift) & 0xffff) as u32) << 5);
            bytes.copy_from_slice(&word.to_le_bytes());
            covered |= 0xffff << shift;
        }
        (value & !covered == 0).then_some(())
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct Artifact {
    pub(super) source: Source,
    pub(super) entry: u64,
    pub(super) deferred: Vec<u64>,
    pub(super) target: Target,
    pub(super) code: Vec<u8>,
    pub(super) points: Vec<StatePoint>,
    pub(super) instruction_count: usize,
    pub(super) layouts: Vec<Layout>,
    pub(super) chain_offset: Option<u32>,
    pub(super) atomic_resumes: Vec<(u64, u32)>,
    pub(super) rebase_safe: bool,
    pub(super) guest_pc_relocations: Vec<GuestPcRelocation>,
}

impl Artifact {
    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "android", target_os = "linux")
    ))]
    pub(crate) fn with_trap(&self, offset: usize) -> Self {
        assert!(offset.is_multiple_of(4) && offset + 4 <= self.code.len());
        let mut code = self.code.clone();
        code[offset..offset + 4].copy_from_slice(&0xd420_0000u32.to_le_bytes());
        Self {
            source: self.source.clone(),
            entry: self.entry,
            deferred: self.deferred.clone(),
            target: self.target,
            code,
            points: self.points.clone(),
            instruction_count: self.instruction_count,
            layouts: self.layouts.clone(),
            chain_offset: self.chain_offset,
            atomic_resumes: self.atomic_resumes.clone(),
            rebase_safe: self.rebase_safe,
            guest_pc_relocations: self.guest_pc_relocations.clone(),
        }
    }
    pub fn source(&self) -> &Source {
        &self.source
    }
    pub fn entry(&self) -> u64 {
        self.entry
    }
    #[cfg_attr(
        all(
            not(test),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(
            dead_code,
            reason = "relative native entry is consumed by the A64 Linux/Android runtime"
        )
    )]
    pub(crate) fn chain_offset(&self) -> Option<u32> {
        self.chain_offset
    }
    #[cfg_attr(
        not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )),
        expect(
            dead_code,
            reason = "atomic continuations are consumed by the native runtime"
        )
    )]
    pub(crate) fn atomic_resume(&self, pc: u64) -> Option<u32> {
        self.atomic_resumes
            .binary_search_by_key(&pc, |(pc, _)| *pc)
            .ok()
            .map(|index| self.atomic_resumes[index].1)
    }
    pub fn deferred(&self) -> &[u64] {
        &self.deferred
    }
    pub fn target(&self) -> Target {
        self.target
    }
    /// 原生入口：代码起点（Rust 入场）、跳转表入口与原子续点。
    pub(super) fn native_entries(&self) -> Vec<u32> {
        std::iter::once(0)
            .chain(self.chain_offset)
            .chain(self.atomic_resumes.iter().map(|&(_, offset)| offset))
            .collect()
    }

    pub fn code(&self) -> &[u8] {
        &self.code
    }
    pub fn state_points(&self) -> &[StatePoint] {
        &self.points
    }
    pub fn layouts(&self) -> &[Layout] {
        &self.layouts
    }
    #[cfg_attr(
        all(
            not(test),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(
            dead_code,
            reason = "relative cache identity is consumed by the native runtime"
        )
    )]
    pub(crate) fn identity(
        entry: u64,
        source: &Source,
        deferred: &[u64],
    ) -> Option<(u64, Source, Vec<u64>)> {
        let base = source.start();
        let entry = entry.checked_sub(base)?;
        let source = Source::from_segments(
            source.isa(),
            source
                .segments()
                .iter()
                .map(|segment| Some((segment.start().checked_sub(base)?, segment.bytes().into())))
                .collect::<Option<Vec<_>>>()?,
        )
        .ok()?;
        let deferred = deferred
            .iter()
            .map(|pc| pc.checked_sub(base))
            .collect::<Option<Vec<_>>>()?;
        Some((entry, source, deferred))
    }
    #[cfg_attr(
        all(
            not(test),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(
            dead_code,
            reason = "safe artifact rebase is consumed by the native runtime"
        )
    )]
    pub(crate) fn rebase_to(&self, entry: u64, source: Source, deferred: Vec<u64>) -> Option<Self> {
        if !self.rebase_safe {
            return None;
        }
        let current = Self::identity(self.entry, self.source(), self.deferred())?;
        let requested = Self::identity(entry, &source, &deferred)?;
        if current != requested {
            return None;
        }
        let delta = i128::from(source.start()) - i128::from(self.source.start());
        if delta % 4096 != 0 {
            return None;
        }
        let shift = |pc: u64| -> Option<u64> {
            let address = i128::from(pc) + delta;
            (address >= 0 && address <= i128::from(u64::MAX)).then_some(address as u64)
        };
        let mut result = self.clone();
        result.entry = entry;
        result.source = source;
        result.deferred = deferred;
        for point in &mut result.points {
            if let Pc::Guest(pc) | Pc::TargetConstant(pc) = &mut point.pc {
                *pc = shift(*pc)?;
            }
        }
        for (pc, _) in &mut result.atomic_resumes {
            *pc = shift(*pc)?;
        }
        for layout in &mut result.layouts {
            for binding in &mut layout.bindings {
                if let crate::recovery::Location::GuestPc(pc) = &mut binding.location {
                    *pc = shift(*pc)?;
                }
            }
            if let Some(operation) = &mut layout.complete_atomic {
                operation.pc = shift(operation.pc)?;
                operation.next_pc = shift(operation.next_pc)?;
            }
        }
        for relocation in &self.guest_pc_relocations {
            relocation.patch(&mut result.code, shift(relocation.value)?)?;
        }
        for relocation in &mut result.guest_pc_relocations {
            relocation.value = shift(relocation.value)?;
        }
        Some(result)
    }
    pub fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        let payload = postcard::to_stdvec(self)?;
        let mut bytes = Vec::with_capacity(16 + payload.len());
        bytes.extend_from_slice(&xxhash_rust::xxh3::xxh3_128(&payload).to_le_bytes());
        bytes.extend_from_slice(&payload);
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8], target: Target) -> Result<Self, &'static str> {
        let (checksum, payload) = bytes
            .split_at_checked(16)
            .ok_or("invalid artifact envelope")?;
        if u128::from_le_bytes(checksum.try_into().expect("sixteen byte checksum"))
            != xxhash_rust::xxh3::xxh3_128(payload)
        {
            return Err("artifact checksum mismatch");
        }
        let artifact: Self =
            postcard::from_bytes(payload).map_err(|_| "invalid artifact encoding")?;
        if artifact.target != target {
            return Err("artifact target mismatch");
        }
        let source = crate::source::Source::from_segments(
            artifact.source.isa(),
            artifact
                .source
                .segments()
                .iter()
                .map(|segment| (segment.start(), segment.bytes().into()))
                .collect(),
        )
        .map_err(|_| "invalid artifact source")?;
        if source != artifact.source {
            return Err("non-canonical artifact source");
        }
        if artifact.code.is_empty()
            || !artifact.code.len().is_multiple_of(4)
            || artifact.instruction_count == 0
            || artifact.source.bytes_at(artifact.entry).is_none()
        {
            return Err("invalid artifact body");
        }
        let mut previous_end = 0;
        for point in &artifact.points {
            if point.start < previous_end
                || point.start >= point.end
                || point.end as usize > artifact.code.len()
                || point.layout as usize >= artifact.layouts.len()
                || !point.start.is_multiple_of(4)
                || !point.end.is_multiple_of(4)
            {
                return Err("invalid artifact state point");
            }
            previous_end = point.end;
        }
        if artifact.chain_offset.is_some_and(|offset| {
            !offset.is_multiple_of(4) || offset as usize >= artifact.code.len()
        }) {
            return Err("invalid artifact chain offset");
        }
        let mut previous_pc = None;
        for &(pc, layout) in &artifact.atomic_resumes {
            if previous_pc.is_some_and(|previous| pc <= previous)
                || layout as usize >= artifact.layouts.len()
            {
                return Err("invalid artifact atomic resume");
            }
            previous_pc = Some(pc);
        }
        if !artifact
            .guest_pc_relocations
            .iter()
            .all(|relocation| relocation.validate(&artifact.code))
        {
            return Err("invalid guest PC relocation");
        }
        Ok(artifact)
    }
    /// memory_fault 由同步 SEGV/BUS 交付方明确提供；BRK 与控制通知传 false。
    /// 仅实际 guest 访存点接受故障专属的 flags 恢复规则。
    pub fn recover(
        &self,
        offset: u32,
        native: &NativeState,
        saved: &Frame,
        memory_fault: bool,
    ) -> Result<Frame, RecoveryError> {
        if saved.isa() != self.source.isa() {
            return Err(RecoveryError::Isa);
        }
        let index = self
            .points
            .partition_point(|point| point.start <= offset)
            .checked_sub(1)
            .ok_or(RecoveryError::Pc)?;
        let point = &self.points[index];
        if offset >= point.end {
            return Err(RecoveryError::Pc);
        }
        let layout = &self.layouts[point.layout as usize];
        let mut result = layout.recover(point.pc, native, saved, self.target)?;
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
        Ok(result)
    }
    pub fn instruction_count(&self) -> usize {
        self.instruction_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{backend::Compiler, source::Isa, target::A64Features};

    fn target() -> Target {
        let features = A64Features::new(false, false);
        Target::new(features, features).unwrap()
    }

    fn artifact() -> Artifact {
        let mut words = vec![0xd503_201fu32; 8];
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap()
    }

    #[test]
    fn disk_packages_verify_the_whole_payload_and_target() {
        let artifact = artifact();
        let encoded = artifact.encode().unwrap();
        let decoded = Artifact::decode(&encoded, target()).unwrap();
        assert_eq!(decoded.encode().unwrap(), encoded);
        for index in [0, encoded.len() - 1] {
            let mut corrupt = encoded.clone();
            corrupt[index] ^= 0x80;
            assert_eq!(
                Artifact::decode(&corrupt, target()).err(),
                Some("artifact checksum mismatch")
            );
        }
        let other = Target::new(
            A64Features::new(false, false).with_crc(true),
            A64Features::new(false, false),
        )
        .unwrap();
        assert_eq!(
            Artifact::decode(&encoded, other).err(),
            Some("artifact target mismatch")
        );
    }

    #[test]
    fn safe_rebase_preserves_code_and_shifts_guest_recovery() {
        let artifact = artifact();
        let source =
            Source::new(Isa::A64, 0x9000, artifact.source().segments()[0].bytes()).unwrap();
        let rebased = artifact
            .rebase_to(0x9000, source.clone(), Vec::new())
            .unwrap();
        assert_eq!(rebased.code(), artifact.code());
        assert_eq!(rebased.source(), &source);
        assert_eq!(rebased.entry(), 0x9000);
        assert!(
            rebased
                .state_points()
                .iter()
                .all(|point| { !matches!(point.pc, Pc::Guest(pc) if pc < 0x9000) })
        );
        let unaligned =
            Source::new(Isa::A64, 0x9004, artifact.source().segments()[0].bytes()).unwrap();
        assert!(artifact.rebase_to(0x9004, unaligned, Vec::new()).is_none());
    }

    #[test]
    fn absolute_control_relocations_patch_only_guest_constants() {
        let mut words = vec![0xd503_201fu32; 8];
        words.push(0x1400_0400);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let artifact =
            Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap();
        let source =
            Source::new(Isa::A64, 0x9000, artifact.source().segments()[0].bytes()).unwrap();
        let rebased = artifact.rebase_to(0x9000, source, Vec::new()).unwrap();
        assert_ne!(rebased.code(), artifact.code());
        assert!(
            rebased
                .state_points()
                .iter()
                .all(|point| { !matches!(point.pc, Pc::Guest(pc) if pc < 0x9000) })
        );
        let encoded = rebased.encode().unwrap();
        Artifact::decode(&encoded, target()).unwrap();
    }

    #[test]
    fn decoded_recovery_offsets_and_layouts_are_structurally_valid() {
        let encoded = artifact().encode().unwrap();
        let mut invalid = Artifact::decode(&encoded, target()).unwrap();
        invalid.points[0].layout = invalid.layouts.len() as u32;
        assert_eq!(
            Artifact::decode(&invalid.encode().unwrap(), target()).err(),
            Some("invalid artifact state point")
        );
        let mut invalid = Artifact::decode(&encoded, target()).unwrap();
        invalid
            .atomic_resumes
            .push((0x1000, invalid.layouts.len() as u32));
        assert_eq!(
            Artifact::decode(&invalid.encode().unwrap(), target()).err(),
            Some("invalid artifact atomic resume")
        );
        let mut invalid = Artifact::decode(&encoded, target()).unwrap();
        invalid.chain_offset = Some(invalid.code.len() as u32);
        assert_eq!(
            Artifact::decode(&invalid.encode().unwrap(), target()).err(),
            Some("invalid artifact chain offset")
        );
    }
}
