//! 执行端持有的映射资源引用,内容由 sentry 经 D-Bus FilesUpdated 交付并确认。
#![forbid(unsafe_code)]

use super::sys;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
};

pub struct FileResource {
    pub file: Arc<OwnedFd>,
    pub identity: (u64, u64),
}

impl FileResource {
    fn new(file: Arc<OwnedFd>) -> io::Result<Self> {
        Ok(Self {
            identity: sys::file_identity(&file)?,
            file,
        })
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "com.github.rosetta.Executor.Error")]
pub enum UpdateError {
    OutOfSync,
    InvalidUpdate,
    Import(String),
    #[zbus(error)]
    ZBus(zbus::Error),
}

pub struct Update {
    pub base_revision: u64,
    pub revision: u64,
    pub descriptors: Vec<(u64, u32)>,
    pub upsert: Vec<(u64, u64)>,
    pub removed: Vec<u64>,
    pub retired: Vec<u64>,
    pub files: Vec<OwnedFd>,
}

#[derive(Default)]
struct State {
    revision: u64,
    bindings: BTreeMap<u64, u64>,
    resources: BTreeMap<u64, Arc<FileResource>>,
}

#[derive(Default)]
pub struct Table {
    state: Mutex<State>,
}

impl Table {
    pub fn seeded(source: u64, id: u64, file: Arc<OwnedFd>) -> io::Result<Self> {
        let resource = Arc::new(FileResource::new(file)?);
        Ok(Self {
            state: Mutex::new(State {
                revision: 0,
                bindings: BTreeMap::from([(source, id)]),
                resources: BTreeMap::from([(id, resource)]),
            }),
        })
    }

    pub fn get(&self, source: u64) -> io::Result<Arc<FileResource>> {
        let state = self.state.lock().expect("mapping resources");
        state
            .bindings
            .get(&source)
            .and_then(|id| state.resources.get(id))
            .cloned()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EBADF))
    }

    // 元组类型对应标准 D-Bus 结构;全部校验和准备成功之前,FD 所有权一直
    // 留在批次里。
    pub fn updated(&self, update: Update) -> Result<u64, UpdateError> {
        let Update {
            base_revision,
            revision,
            descriptors,
            upsert,
            removed,
            retired,
            files,
        } = update;
        let mut state = self.state.lock().expect("mapping resources");
        if revision <= state.revision {
            return Ok(state.revision);
        }
        if base_revision != state.revision || revision <= base_revision {
            return Err(UpdateError::OutOfSync);
        }
        if files.len() > 64 || descriptors.len() != files.len() {
            return Err(UpdateError::InvalidUpdate);
        }
        let removed_set: BTreeSet<_> = removed.iter().copied().collect();
        let retired_set: BTreeSet<_> = retired.iter().copied().collect();
        if removed_set.len() != removed.len()
            || retired_set.len() != retired.len()
            || retired.iter().any(|id| !state.resources.contains_key(id))
        {
            return Err(UpdateError::InvalidUpdate);
        }
        let mut files: Vec<_> = files.into_iter().map(Some).collect();
        let mut imported = BTreeMap::new();
        for (id, index) in descriptors {
            if id == 0 || state.resources.contains_key(&id) || imported.contains_key(&id) {
                return Err(UpdateError::InvalidUpdate);
            }
            let file = files
                .get_mut(index as usize)
                .and_then(Option::take)
                .ok_or(UpdateError::InvalidUpdate)?;
            let resource = FileResource::new(Arc::new(file))
                .map_err(|error| UpdateError::Import(error.to_string()))?;
            imported.insert(id, Arc::new(resource));
        }
        let mut changed = BTreeSet::new();
        for &(source, id) in &upsert {
            if source > i32::MAX as u64
                || !changed.insert(source)
                || removed_set.contains(&source)
                || retired_set.contains(&id)
                || (!state.resources.contains_key(&id) && !imported.contains_key(&id))
            {
                return Err(UpdateError::InvalidUpdate);
            }
        }
        if !retired_set.is_empty()
            && state.bindings.iter().any(|(source, id)| {
                retired_set.contains(id)
                    && !removed_set.contains(source)
                    && !changed.contains(source)
            })
        {
            return Err(UpdateError::InvalidUpdate);
        }

        state.resources.extend(imported);
        state.bindings.extend(upsert);
        for source in removed {
            state.bindings.remove(&source);
        }
        let released: Vec<_> = retired
            .into_iter()
            .filter_map(|id| state.resources.remove(&id))
            .collect();
        state.revision = revision;
        drop(state);
        // 现有映射可能仍持有这些资源。最后的引用在表锁之外关闭,
        // 不撤销仍在使用的映射。
        drop(released);
        Ok(revision)
    }

    #[cfg(feature = "probe")]
    pub fn count(&self) -> usize {
        self.state
            .lock()
            .expect("mapping resources")
            .resources
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::{MemfdFlags, memfd_create};
    use std::{fs::File, io::Write, os::fd::OwnedFd};

    fn content(bytes: &[u8]) -> OwnedFd {
        let mut file =
            File::from(memfd_create(c"mapping-table-test", MemfdFlags::CLOEXEC).unwrap());
        file.write_all(bytes).unwrap();
        file.into()
    }

    #[test]
    fn invalid_update_is_atomic_and_retirement_keeps_mapping_reference() {
        let table = Table::seeded(10, 1, Arc::new(content(b"seed"))).unwrap();
        let original = table.get(10).unwrap();
        let update = Update {
            base_revision: 0,
            revision: 1,
            descriptors: vec![(2, 0)],
            upsert: vec![(20, 2), (21, 999)],
            removed: vec![],
            retired: vec![],
            files: vec![content(b"candidate")],
        };
        assert!(matches!(
            table.updated(update),
            Err(UpdateError::InvalidUpdate)
        ));
        assert_eq!(table.state.lock().unwrap().revision, 0);
        assert_eq!(table.state.lock().unwrap().resources.len(), 1);
        assert_eq!(
            table.get(20).err().unwrap().raw_os_error(),
            Some(libc::EBADF)
        );
        assert!(Arc::ptr_eq(&original, &table.get(10).unwrap()));

        assert!(matches!(
            table.updated(Update {
                base_revision: 0,
                revision: 1,
                descriptors: vec![],
                upsert: vec![],
                removed: vec![],
                retired: vec![1],
                files: vec![],
            }),
            Err(UpdateError::InvalidUpdate)
        ));
        assert_eq!(table.state.lock().unwrap().revision, 0);
        assert!(Arc::ptr_eq(&original, &table.get(10).unwrap()));

        let weak = Arc::downgrade(&original);
        assert_eq!(
            table
                .updated(Update {
                    base_revision: 0,
                    revision: 1,
                    descriptors: vec![],
                    upsert: vec![],
                    removed: vec![10],
                    retired: vec![1],
                    files: vec![],
                })
                .unwrap(),
            1
        );
        assert!(table.get(10).is_err());
        let mut bytes = [0; 4];
        assert_eq!(sys::file_bytes(&original.file, 0, &mut bytes).unwrap(), 4);
        assert_eq!(&bytes, b"seed");
        drop(original);
        assert!(weak.upgrade().is_none());
    }
}
