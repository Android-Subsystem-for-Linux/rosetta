//! Per-peer codec instance quota enforcement (default max 4 concurrent instances per owner)
//! and global idle-state transition tracking for `CodecService`'s 60-second auto-reclaim policy.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use asl_foundation::sync::MutexUnpoisonExt;
use tokio::sync::mpsc;

use crate::protocol::NativeCodecEvent;

/// Maximum simultaneous hardware decoder + encoder instances permitted per peer/connection owner.
pub const MAX_INSTANCES_PER_OWNER: usize = 4;

struct QuotaState {
    active_conns: usize,
    total_instances: usize,
    per_owner: HashMap<u64, usize>,
    last_emitted_idle: bool,
}

/// Shared quota and idle tracker with RAII permits for connections and codec instances.
pub struct InstanceQuota {
    max_per_owner: usize,
    idle_flag: AtomicBool,
    state: Mutex<QuotaState>,
    events_tx: Mutex<Option<mpsc::UnboundedSender<NativeCodecEvent>>>,
}

impl InstanceQuota {
    pub fn new(
        max_per_owner: usize,
        events_tx: Option<mpsc::UnboundedSender<NativeCodecEvent>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            max_per_owner: max_per_owner.max(1),
            idle_flag: AtomicBool::new(true),
            state: Mutex::new(QuotaState {
                active_conns: 0,
                total_instances: 0,
                per_owner: HashMap::new(),
                last_emitted_idle: true,
            }),
            events_tx: Mutex::new(events_tx),
        })
    }

    pub fn is_idle(&self) -> bool {
        self.idle_flag.load(Ordering::Acquire)
    }

    pub fn active_instances_for(&self, owner_id: u64) -> usize {
        self.state
            .lock_unpoison()
            .per_owner
            .get(&owner_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn acquire_connection(self: &Arc<Self>) -> ConnectionPermit {
        {
            let mut st = self.state.lock_unpoison();
            st.active_conns += 1;
            self.update_idle_locked(&mut st);
        }
        ConnectionPermit {
            quota: Arc::clone(self),
        }
    }

    /// Acquires one codec instance slot for `owner_id`, returning `Err(-libc::EMFILE)` if the
    /// owner has reached `max_per_owner`.
    pub fn try_acquire_instance(self: &Arc<Self>, owner_id: u64) -> Result<InstancePermit, i32> {
        let mut st = self.state.lock_unpoison();
        let cur = st.per_owner.get(&owner_id).copied().unwrap_or(0);
        if cur >= self.max_per_owner {
            return Err(-libc::EMFILE);
        }
        st.per_owner.insert(owner_id, cur + 1);
        st.total_instances += 1;
        self.update_idle_locked(&mut st);
        Ok(InstancePermit {
            quota: Arc::clone(self),
            owner_id,
        })
    }

    pub fn close_events(&self) {
        self.events_tx.lock_unpoison().take();
    }

    fn release_connection(&self) {
        let mut st = self.state.lock_unpoison();
        st.active_conns = st.active_conns.saturating_sub(1);
        self.update_idle_locked(&mut st);
    }

    fn release_instance(&self, owner_id: u64) {
        let mut st = self.state.lock_unpoison();
        if let Some(cnt) = st.per_owner.get_mut(&owner_id) {
            if *cnt <= 1 {
                st.per_owner.remove(&owner_id);
            } else {
                *cnt -= 1;
            }
        }
        st.total_instances = st.total_instances.saturating_sub(1);
        self.update_idle_locked(&mut st);
    }

    fn update_idle_locked(&self, st: &mut QuotaState) {
        let now_idle = st.active_conns == 0 && st.total_instances == 0;
        self.idle_flag.store(now_idle, Ordering::Release);
        if now_idle != st.last_emitted_idle {
            st.last_emitted_idle = now_idle;
            if let Some(tx) = self.events_tx.lock_unpoison().as_ref() {
                let _ = tx.send(NativeCodecEvent::IdleChanged { idle: now_idle });
            }
        }
    }
}

/// RAII guard tracking one active client connection.
pub struct ConnectionPermit {
    quota: Arc<InstanceQuota>,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.quota.release_connection();
    }
}

/// RAII guard tracking one active hardware decoder or encoder instance against its owner's quota.
pub struct InstancePermit {
    quota: Arc<InstanceQuota>,
    owner_id: u64,
}

impl Drop for InstancePermit {
    fn drop(&mut self) {
        self.quota.release_instance(self.owner_id);
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    #[test]
    fn enforces_per_owner_quota_and_releases_on_drop() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let quota = InstanceQuota::new(MAX_INSTANCES_PER_OWNER, Some(tx));
        assert!(quota.is_idle());

        let mut owner1_permits = Vec::new();
        for i in 0..MAX_INSTANCES_PER_OWNER {
            owner1_permits.push(quota.try_acquire_instance(100).expect("within quota"));
            assert_eq!(quota.active_instances_for(100), i + 1);
        }
        assert!(!quota.is_idle());
        assert_eq!(
            rx.try_recv().ok(),
            Some(NativeCodecEvent::IdleChanged { idle: false })
        );

        // 5th instance for owner 100 returns -EMFILE.
        assert_eq!(quota.try_acquire_instance(100).err(), Some(-libc::EMFILE));

        // Independent owner 200 still has its full quota.
        let owner2 = quota.try_acquire_instance(200).expect("owner 200 quota");
        assert_eq!(quota.active_instances_for(200), 1);

        // Dropping one permit frees a slot for owner 100.
        owner1_permits.pop();
        assert_eq!(quota.active_instances_for(100), 3);
        let replacement = quota.try_acquire_instance(100).expect("slot freed");
        owner1_permits.push(replacement);

        // Dropping everything transitions back to idle once.
        drop(owner1_permits);
        assert!(!quota.is_idle());
        drop(owner2);
        assert!(quota.is_idle());
        assert_eq!(
            rx.try_recv().ok(),
            Some(NativeCodecEvent::IdleChanged { idle: true })
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn connection_permit_tracks_idle_even_with_zero_instances() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let quota = InstanceQuota::new(MAX_INSTANCES_PER_OWNER, Some(tx));
        let conn = quota.acquire_connection();
        assert!(!quota.is_idle());
        assert_eq!(
            rx.try_recv().ok(),
            Some(NativeCodecEvent::IdleChanged { idle: false })
        );
        drop(conn);
        assert!(quota.is_idle());
        assert_eq!(
            rx.try_recv().ok(),
            Some(NativeCodecEvent::IdleChanged { idle: true })
        );
    }
}
