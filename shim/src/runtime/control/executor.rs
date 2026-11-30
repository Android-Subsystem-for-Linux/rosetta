//! 执行端控制接口；资源表提交后合并监测事件，进程名更新独立于映射表。

use super::pressure::PressureWake;
use crate::runtime::{
    files::{Table, Update, UpdateError},
    hosted::ProcessNameSetter,
};
use std::{os::fd::OwnedFd, sync::Arc};

pub(super) struct ExecutorControl {
    mappings: Arc<Table>,
    wake: Arc<PressureWake>,
    process_name: Option<Arc<dyn ProcessNameSetter>>,
}

impl ExecutorControl {
    pub(super) fn new(
        mappings: Arc<Table>,
        wake: Arc<PressureWake>,
        process_name: Option<Arc<dyn ProcessNameSetter>>,
    ) -> Self {
        Self {
            mappings,
            wake,
            process_name,
        }
    }
}

#[zbus::interface(name = "com.github.rosetta.ExecutorControl")]
impl ExecutorControl {
    fn set_process_name(&self, name: Vec<u8>) -> zbus::fdo::Result<()> {
        if name.len() > 15 || name.contains(&0) {
            return Err(zbus::fdo::Error::InvalidArgs("invalid Linux comm".into()));
        }
        let setter = self.process_name.as_ref().ok_or_else(|| {
            zbus::fdo::Error::NotSupported("process title is not provided by this host".into())
        })?;
        if !setter.set_process_name(name) {
            return Err(zbus::fdo::Error::Failed("host process title update failed".into()));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // 既定 D-Bus 方法固定为七个参数。
    fn files_updated(
        &self,
        base_revision: u64,
        revision: u64,
        descriptors: Vec<(u64, u32, u32)>,
        upsert: Vec<(u64, u64)>,
        removed: Vec<u64>,
        retired: Vec<u64>,
        files: Vec<zbus::OwnedFd>,
    ) -> Result<u64, UpdateError> {
        let resources_changed = !descriptors.is_empty() || !retired.is_empty();
        let revision = self.mappings.updated(Update {
            base_revision,
            revision,
            descriptors,
            upsert,
            removed,
            retired,
            files: files.into_iter().map(OwnedFd::from).collect(),
        })?;
        if resources_changed {
            self.wake.changed();
        }
        Ok(revision)
    }
}
