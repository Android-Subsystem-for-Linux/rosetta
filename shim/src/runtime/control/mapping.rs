//! 七个既定线参数只在这里接收；资源表提交以后才合并监测事件。

use super::pressure::PressureWake;
use crate::runtime::files::{Table, Update, UpdateError};
use std::{os::fd::OwnedFd, sync::Arc};

pub(super) struct MappingControl {
    mappings: Arc<Table>,
    wake: Arc<PressureWake>,
}

impl MappingControl {
    pub(super) fn new(mappings: Arc<Table>, wake: Arc<PressureWake>) -> Self {
        Self { mappings, wake }
    }
}

#[zbus::interface(name = "com.github.rosetta.MappingControl")]
impl MappingControl {
    #[allow(clippy::too_many_arguments)] // 既定 D-Bus 方法固定为七个参数。
    fn files_updated(
        &self,
        base_revision: u64,
        revision: u64,
        descriptors: Vec<(u64, u32, u32)>,
        upsert: Vec<(u64, u64)>,
        removed: Vec<u64>,
        retired: Vec<u64>,
        files: Vec<zbus::zvariant::OwnedFd>,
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
