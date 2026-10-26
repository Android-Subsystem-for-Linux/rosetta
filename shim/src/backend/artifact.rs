//! 不可变机器码、来源与精确恢复记录；不持有执行映射。

use crate::{
    recovery::{Layout, NativeState, Pc, RecoveryError},
    source::Source,
    state::Frame,
    target::Target,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatePoint {
    pub start: u32,
    pub end: u32,
    pub pc: Pc,
    pub layout: u32,
    /// 只标记真正的 guest 访存指令，不包含读取内部状态帧的前导代码。
    pub memory: bool,
}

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
    pub fn code(&self) -> &[u8] {
        &self.code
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
