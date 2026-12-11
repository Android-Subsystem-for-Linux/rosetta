//! 执行端控制接口；资源表提交后合并监测事件，进程名更新独立于映射表。

use super::pressure::PressureWake;
use crate::runtime::{
    files::{Table, Update, UpdateError},
    hosted::title,
};
use std::{os::fd::OwnedFd, sync::Arc};

/// Linux `TASK_COMM_LEN` counts the trailing NUL inside its 16 bytes.
const MAX_COMM_LEN: usize = 15;

pub(super) struct ExecutorControl {
    mappings: Arc<Table>,
    wake: Arc<PressureWake>,
}

impl ExecutorControl {
    pub(super) fn new(mappings: Arc<Table>, wake: Arc<PressureWake>) -> Self {
        Self { mappings, wake }
    }
}

#[zbus::interface(name = "com.github.rosetta.ExecutorControl")]
impl ExecutorControl {
    #[allow(clippy::unused_self)] // zbus::interface 宏要求方法带接收者。
    fn set_process_name(&self, name: &[u8]) -> zbus::fdo::Result<()> {
        if name.len() > MAX_COMM_LEN || name.contains(&0) {
            return Err(zbus::fdo::Error::InvalidArgs("invalid Linux comm".into()));
        }
        title::set(name).map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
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
