//! 多 `Target` 持久缓存池：按编译条件隔离 `SHC3` 实例，避免进程切换配置时整池停用。
#![deny(unsafe_code)]

use super::Cache;
use crate::target::Target;
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// 单进程内同时保活的 `SHC3` `Target` 实例上限（含 attach 基础目标），防止恶意切换配置膨胀线程与映射。
pub(in crate::runtime) const MAX_ACTIVE_TARGETS: usize = 4;

pub(in crate::runtime) struct CachePool {
    root_dir: Option<PathBuf>,
    base_target: Target,
    base_cache: Arc<Cache>,
    by_target: Mutex<HashMap<Target, Arc<Cache>>>,
}

impl CachePool {
    pub(in crate::runtime) fn new(
        base_target: Target,
        root_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        let base_cache = Arc::new(Cache::start(base_target, root_dir.clone())?);
        Ok(Self {
            root_dir,
            base_target,
            base_cache,
            by_target: Mutex::new(HashMap::new()),
        })
    }

    /// 获取 `target` 对应的持久缓存实例；未启用持久缓存或达到活跃 `Target` 上限时返回 `None`。
    /// 命中 `base_target` 零锁返回；其余 `Target` 按需懒启动并在上限内常驻，绝不在持锁期间析构或 join 线程。
    pub(in crate::runtime) fn cache_for(&self, target: Target) -> Option<Arc<Cache>> {
        self.root_dir.as_ref()?;
        if target == self.base_target {
            return Some(Arc::clone(&self.base_cache));
        }
        let guard = self.by_target.lock().expect("cache pool poisoned");
        if let Some(existing) = guard.get(&target) {
            return Some(Arc::clone(existing));
        }
        if guard.len() >= MAX_ACTIVE_TARGETS - 1 {
            return None;
        }
        let root_dir = self.root_dir.clone();
        drop(guard);
        let created = match Cache::start(target, root_dir) {
            Ok(cache) => Arc::new(cache),
            Err(error) => {
                log::debug!("persistent cache pool start failed for {target:?}: {error}");
                return None;
            }
        };
        let mut guard = self.by_target.lock().expect("cache pool poisoned");
        if let Some(existing) = guard.get(&target) {
            let winner = Arc::clone(existing);
            drop(guard);
            drop(created);
            return Some(winner);
        }
        if guard.len() >= MAX_ACTIVE_TARGETS - 1 {
            drop(guard);
            drop(created);
            return None;
        }
        guard.insert(target, Arc::clone(&created));
        Some(created)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn flush_all(&self) {
        self.base_cache.flush();
        let caches: Vec<Arc<Cache>> = self
            .by_target
            .lock()
            .expect("cache pool poisoned")
            .values()
            .cloned()
            .collect();
        for cache in caches {
            cache.flush();
        }
    }

    #[cfg(test)]
    pub(in crate::runtime) fn len_for(&self, target: Target) -> usize {
        if target == self.base_target {
            return self.base_cache.len();
        }
        let existing = self
            .by_target
            .lock()
            .expect("cache pool poisoned")
            .get(&target)
            .cloned();
        existing.map_or(0, |cache| cache.len())
    }

    #[cfg(test)]
    pub(in crate::runtime) fn active_targets(&self) -> usize {
        if self.root_dir.is_none() {
            return 0;
        }
        1 + self.by_target.lock().expect("cache pool poisoned").len()
    }
}
