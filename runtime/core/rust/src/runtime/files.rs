//! 一条控制连接的映射资源表。更新批次一次提交，已有映射持有的引用独立存活。
#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
};

mod resource;
pub use resource::FileResource;
mod execution;
pub use execution::ExecutionImage;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("out of sync")]
    OutOfSync,
    #[error("invalid update")]
    InvalidUpdate,
    #[error("import failed: {0}")]
    Import(String),
}

/// 字段顺序与既定 FilesUpdated 七个参数相同；接收即取得本批 FD 的所有权。
pub struct Update {
    pub base_revision: u64,
    pub revision: u64,
    pub descriptors: Vec<(u64, u32, i32)>,
    pub upsert: Vec<(u64, u64)>,
    pub removed: Vec<u64>,
    pub retired: Vec<u64>,
    pub files: Vec<OwnedFd>,
}

/// 只拥有尚未提交的批次，不拥有或复制资源表状态。
struct Prepared {
    base_revision: u64,
    revision: u64,
    resources: BTreeMap<u64, Arc<FileResource>>,
    upsert: BTreeMap<u64, u64>,
    removed: BTreeSet<u64>,
    retired: BTreeSet<u64>,
}

impl Update {
    pub fn from_proto(decoded: crate::bootstrap::FilesUpdate, files: Vec<OwnedFd>) -> Self {
        Self {
            base_revision: decoded.base_revision,
            revision: decoded.revision,
            descriptors: decoded
                .descriptors
                .into_iter()
                .map(|d| (d.id, d.fd_index, d.kind))
                .collect(),
            upsert: decoded
                .upsert
                .into_iter()
                .map(|b| (b.source_fd, b.descriptor_id))
                .collect(),
            removed: decoded.removed,
            retired: decoded.retired,
            files,
        }
    }

    fn prepare(self) -> Result<Prepared, UpdateError> {
        let Self {
            base_revision,
            revision,
            descriptors,
            upsert,
            removed,
            retired,
            files,
        } = self;
        if files.len() > 64 || descriptors.len() != files.len() {
            return Err(UpdateError::InvalidUpdate);
        }
        let upsert_count = upsert.len();
        let removed_count = removed.len();
        let retired_count = retired.len();
        let upsert: BTreeMap<_, _> = upsert.into_iter().collect();
        let removed: BTreeSet<_> = removed.into_iter().collect();
        let retired: BTreeSet<_> = retired.into_iter().collect();
        if upsert.len() != upsert_count
            || removed.len() != removed_count
            || retired.len() != retired_count
            || removed.iter().any(|source| *source > i32::MAX as u64)
            || upsert.iter().any(|(source, id)| {
                *source > i32::MAX as u64 || removed.contains(source) || retired.contains(id)
            })
        {
            return Err(UpdateError::InvalidUpdate);
        }
        let mut files: Vec<_> = files.into_iter().map(Some).collect();
        let mut resources = BTreeMap::new();
        for (id, index, kind) in descriptors {
            if id == 0 || resources.contains_key(&id) {
                return Err(UpdateError::InvalidUpdate);
            }
            let file = files
                .get_mut(index as usize)
                .and_then(Option::take)
                .ok_or(UpdateError::InvalidUpdate)?;
            let resource = FileResource::new(Arc::new(file), kind)
                .map_err(|error| UpdateError::Import(error.to_string()))?;
            resources.insert(id, Arc::new(resource));
        }
        Ok(Prepared {
            base_revision,
            revision,
            resources,
            upsert,
            removed,
            retired,
        })
    }
}

#[derive(Default)]
struct State {
    revision: u64,
    bindings: BTreeMap<u64, u64>,
    resources: BTreeMap<u64, Arc<FileResource>>,
}

impl State {
    fn revision(&self, base: u64, next: u64) -> Result<Option<u64>, UpdateError> {
        if next <= self.revision {
            // 已提交批次不再校验其资源；重复交付的 FD 随批次在锁外释放。
            Ok(Some(self.revision))
        } else if base != self.revision || base.checked_add(1) != Some(next) {
            Err(UpdateError::OutOfSync)
        } else {
            Ok(None)
        }
    }

    fn validate(&self, batch: &Prepared) -> Result<(), UpdateError> {
        if batch
            .resources
            .keys()
            .any(|id| self.resources.contains_key(id))
            || batch
                .retired
                .iter()
                .any(|id| !self.resources.contains_key(id))
            || batch
                .upsert
                .values()
                .any(|id| !self.resources.contains_key(id) && !batch.resources.contains_key(id))
            || (!batch.retired.is_empty()
                && self.bindings.iter().any(|(source, id)| {
                    batch.retired.contains(id)
                        && !batch.removed.contains(source)
                        && !batch.upsert.contains_key(source)
                }))
        {
            return Err(UpdateError::InvalidUpdate);
        }
        Ok(())
    }
}

/// 关联与资源仅在这一份 State 内维护。映射取出 Arc 后不持有表锁。
#[derive(Default)]
pub struct Table {
    state: Mutex<State>,
}

impl Table {
    /// 表仍持有的描述符资源数。退役后仅由映射持有的 FD 不在其中，
    /// 因此该诊断值不能用来替代进程实际 FD 压力。
    pub fn resource_count(&self) -> usize {
        self.state.lock().expect("映射资源表锁损坏").resources.len()
    }

    pub fn seeded(source: u64, id: u64, file: Arc<OwnedFd>) -> io::Result<Self> {
        if source > i32::MAX as u64 || id == 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let resource = Arc::new(FileResource::new(file, 0)?);
        Ok(Self {
            state: Mutex::new(State {
                revision: 0,
                bindings: BTreeMap::from([(source, id)]),
                resources: BTreeMap::from([(id, resource)]),
            }),
        })
    }

    pub fn get(&self, source: u64) -> io::Result<Arc<FileResource>> {
        let state = self.state.lock().expect("映射资源表锁损坏");
        state
            .bindings
            .get(&source)
            .and_then(|id| state.resources.get(id))
            .cloned()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EBADF))
    }

    pub fn updated(&self, update: Update) -> Result<u64, UpdateError> {
        {
            let state = self.state.lock().expect("映射资源表锁损坏");
            if let Some(applied) = state.revision(update.base_revision, update.revision)? {
                return Ok(applied);
            }
        }
        // fstat/fcntl、分配和失败 FD 回收不占表锁；提交前重新核对序号，避免
        // 准备期间另一批已提交后覆盖其结果。Sentry 原本串行发送更新。
        let batch = update.prepare()?;
        let mut released = Vec::with_capacity(batch.retired.len());
        let mut state = self.state.lock().expect("映射资源表锁损坏");
        if let Some(applied) = state.revision(batch.base_revision, batch.revision)? {
            return Ok(applied);
        }
        state.validate(&batch)?;
        state.resources.extend(batch.resources);
        state.bindings.extend(batch.upsert);
        for source in batch.removed {
            state.bindings.remove(&source);
        }
        for id in batch.retired {
            released.push(state.resources.remove(&id).expect("已验证退役资源"));
        }
        state.revision = batch.revision;
        drop(state);
        // 此处只释放表的引用，仍有映射/读取者持有的资源继续存活。
        drop(released);
        Ok(batch.revision)
    }
}

#[cfg(test)]
mod tests;
