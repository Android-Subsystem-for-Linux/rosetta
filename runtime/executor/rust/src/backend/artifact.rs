//! 不可变机器码、来源与精确恢复记录；不持有执行映射。

use crate::{
    recovery::{Layout, NativeState, Pc, RecoveryError},
    source::Source,
    state::Frame,
    target::Target,
};

mod compact_layout;
mod package;
mod recovery;
mod relocation;

pub(crate) use package::CachedPackage;
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
pub(crate) use package::MaterializedPackage;
pub use recovery::RecoveryTable;
pub use relocation::{ExitSlot, ExitSlotKind, GuestPcRelocation};

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone)]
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
    pub(super) exit_slots: Vec<ExitSlot>,
    pub(super) x64_features: u8,
    pub(super) has_soft_mmu: bool,
    pub(super) has_a64_exclusive: bool,
    pub(super) needs_atomic_sync: bool,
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
            exit_slots: self.exit_slots.clone(),
            x64_features: self.x64_features,
            has_soft_mmu: self.has_soft_mmu,
            has_a64_exclusive: self.has_a64_exclusive,
            needs_atomic_sync: self.needs_atomic_sync,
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
        all(
            not(test),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(
            dead_code,
            reason = "atomic continuations are consumed by the native runtime"
        )
    )]
    pub(crate) fn atomic_resumes(&self) -> &[(u64, u32)] {
        &self.atomic_resumes
    }

    pub(crate) fn encode_recovery(&self) -> Result<Box<[u8]>, RecoveryError> {
        RecoveryTable::encode(self.entry, &self.points, &self.layouts)
    }

    /// 离线字典训练与体积基准专用：产出与持久缓存完全一致的 `CachedPackage` 未压缩字节。
    pub fn encode_cached_package(self) -> Option<Vec<u8>> {
        let recovery = self.encode_recovery().ok()?;
        CachedPackage::from_compiled(self, recovery)?
            .to_bytes()
            .ok()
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

    #[cfg_attr(
        all(
            not(test),
            not(all(
                target_arch = "aarch64",
                any(target_os = "android", target_os = "linux")
            ))
        ),
        expect(dead_code, reason = "exit slots are filled by the native runtime")
    )]
    pub(crate) fn exit_slots(&self) -> &[ExitSlot] {
        &self.exit_slots
    }

    pub fn state_points(&self) -> &[StatePoint] {
        &self.points
    }

    pub fn layouts(&self) -> &[Layout] {
        &self.layouts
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
        RecoveryTable::recover_from(
            &self.points,
            &self.layouts,
            self.source.isa(),
            self.target,
            offset,
            native,
            saved,
            memory_fault,
        )
        .map(|(frame, _)| frame)
    }

    pub fn instruction_count(&self) -> usize {
        self.instruction_count
    }

    pub fn x64_features(&self) -> u8 {
        self.x64_features
    }

    pub fn has_soft_mmu(&self) -> bool {
        self.has_soft_mmu
    }

    pub fn has_a64_exclusive(&self) -> bool {
        self.has_a64_exclusive
    }

    pub fn needs_atomic_sync(&self) -> bool {
        self.needs_atomic_sync
    }
}
