//! Shared O(1) lookup table mapping host memfd `(st_dev, st_ino)` identities created by
//! `KumquatServer` to their gfxstream `ColorBuffer` resource handles (`cb_handle`).

use std::collections::HashMap;
use std::os::fd::BorrowedFd;
use std::sync::RwLock;

use rustix::fs::fstat;

/// Thread-safe `(st_dev, st_ino) <-> cb_handle` registry shared by `KumquatServer` and
/// `WaylandServer` inside the same `DisplayRole` process.
#[derive(Default)]
pub struct GpuRegistry {
    inner: RwLock<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    by_inode: HashMap<(u64, u64), u32>,
    by_handle: HashMap<u32, (u64, u64)>,
}

impl GpuRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_fd(&self, fd: BorrowedFd<'_>, cb_handle: u32) -> Result<(u64, u64), String> {
        let key = fd_identity(fd)?;
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(old_key) = guard.by_handle.insert(cb_handle, key)
            && old_key != key
        {
            guard.by_inode.remove(&old_key);
        }
        guard.by_inode.insert(key, cb_handle);
        Ok(key)
    }

    pub fn lookup_fd(&self, fd: BorrowedFd<'_>) -> Option<u32> {
        let key = fd_identity(fd).ok()?;
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_inode
            .get(&key)
            .copied()
    }

    pub fn remove_handle(&self, cb_handle: u32) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(key) = guard.by_handle.remove(&cb_handle) {
            guard.by_inode.remove(&key);
        }
    }
}

pub fn fd_identity(fd: BorrowedFd<'_>) -> Result<(u64, u64), String> {
    let st = fstat(fd).map_err(|e| format!("fstat dmabuf fd: {e}"))?;
    #[allow(clippy::unnecessary_cast)]
    Ok((st.st_dev as u64, st.st_ino as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn registers_looks_up_and_removes_by_handle() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("rosetta-gpu-reg-{}.tmp", std::process::id()));
        let file = std::fs::File::create(&path).expect("create temp");
        let reg = GpuRegistry::new();
        reg.register_fd(file.as_fd(), 0x4000_0001).expect("reg");
        assert_eq!(reg.lookup_fd(file.as_fd()), Some(0x4000_0001));
        reg.remove_handle(0x4000_0001);
        assert_eq!(reg.lookup_fd(file.as_fd()), None);
        let _ = std::fs::remove_file(path);
    }
}
