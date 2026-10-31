use crate::{backend::Artifact, runtime::Executable};
use std::sync::Arc;

impl Executable {
    pub(in crate::runtime) fn new(
        artifact: Arc<Artifact>,
        mapping: Arc<crate::runtime::Mapping>,
        offset: usize,
    ) -> Self {
        let entry = artifact.chain_offset().map_or(0, |chain| {
            mapping.execute.as_ptr() as u64 + offset as u64 + u64::from(chain)
        });
        Self {
            artifact,
            mapping,
            offset,
            entry,
        }
    }

    pub fn artifact(&self) -> &Artifact {
        &self.artifact
    }

    /// 跳转表中的产物入口地址；不可衔接的产物为 0。
    pub(in crate::runtime) fn native_entry(&self) -> u64 {
        self.entry
    }

    /// 本产物机器码在执行映射中的起点。
    pub(in crate::runtime) fn code_address(&self) -> u64 {
        self.mapping.execute.as_ptr() as u64 + self.offset as u64
    }
}
