//! 执行进程内的预备索引:已解码、等待导入的发射物,按字节与条数有界淘汰。
#![forbid(unsafe_code)]

use super::*;

pub(super) type Key = (String, u16, u32, bool);

pub(super) struct Prepared {
    pub(super) record: Arc<Record>,
    pub(super) bytes: usize,
    pub(super) touched: u64,
}
impl Prepared {
    pub(super) fn size(record: &Record, group: &str) -> usize {
        // 按每条记录保守计入两份键，组内共享的查询键也不摊薄预算。
        Self::emission_size(&record.emission) + 2 * group.len()
    }
    pub(super) fn emission_size(e: &Emission) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of::<Record>()
            + 2 * std::mem::size_of::<usize>() // Arc计数
            + std::mem::size_of::<Key>()
            + std::mem::size_of::<(u64, (Key, usize))>()
            + e.code.len() * 4
            + e.source_word_count() * 4
            + e.additional_sources.len() * std::mem::size_of::<crate::translate::SourceRange>()
            + e.relocations.len() * std::mem::size_of::<crate::translate::Relocation>()
            + e.exits.len() * std::mem::size_of::<crate::translate::Exit>()
            + e.fault_recipes.len() * std::mem::size_of::<crate::translate::FaultRecipe>()
            + e.recovery_states
                .iter()
                .map(|state| {
                    std::mem::size_of::<crate::translate::RecoveryState>()
                        + state.vector_spills.len() * std::mem::size_of::<(u8, u32)>()
                })
                .sum::<usize>()
    }
}
#[derive(Default)]
pub(super) struct State {
    pub(super) records: BTreeMap<Key, Vec<Prepared>>,
    /// records的派生访问顺序，位置随swap_remove同步；没有第二份发射物。
    order: BTreeMap<u64, (Key, usize)>,
    pub(super) requested: HashMap<String, Instant>,
    pub(super) loaded: HashMap<String, HashSet<String>>,
    pub(super) loaded_count: usize,
    pub(super) bytes: usize,
    pub(super) count: usize,
    pub(super) clock: u64,
}
impl State {
    fn next_stamp(&mut self) -> u64 {
        if self.clock == u64::MAX {
            for (index, (key, slot)) in std::mem::take(&mut self.order).into_values().enumerate() {
                let stamp = index as u64 + 1;
                self.records.get_mut(&key).expect("prepared key")[slot].touched = stamp;
                self.order.insert(stamp, (key, slot));
            }
            self.clock = self.order.len() as u64;
        }
        self.clock += 1;
        self.clock
    }

    pub(super) fn touch(&mut self, key: &Key, record: &Arc<Record>) {
        let Some((index, stamp)) = self.records.get(key).and_then(|entries| {
            entries.iter().enumerate().find_map(|(index, entry)| {
                Arc::ptr_eq(&entry.record, record).then_some((index, entry.touched))
            })
        }) else {
            // 锁外快照可以活过淘汰；不能更新后来占据同一位置的记录。
            return;
        };
        self.order.remove(&stamp).expect("prepared access order");
        let stamp = self.next_stamp();
        self.records.get_mut(key).expect("prepared key")[index].touched = stamp;
        self.order.insert(stamp, (key.clone(), index));
    }

    pub(super) fn is_loaded(&self, group: &str, key: &str) -> bool {
        self.loaded
            .get(group)
            .is_some_and(|keys| keys.contains(key))
    }
    pub(super) fn mark_loaded(&mut self, group: String, key: String) {
        if self.is_loaded(&group, &key) {
            return;
        }
        if self.loaded_count >= PREPARED_RECORDS
            && let Some(oldest) = self.loaded.keys().next().cloned()
            && let Some(keys) = self.loaded.remove(&oldest)
        {
            self.loaded_count -= keys.len();
        }
        self.loaded.entry(group).or_default().insert(key);
        self.loaded_count += 1;
    }
    pub(super) fn insert(&mut self, group: &str, record: Record) {
        if record.emission.tier == CodeTier::Profiling {
            return;
        }
        let bytes = Prepared::size(&record, group);
        if bytes > PREPARED_BYTES {
            return;
        }
        let key = (
            group.to_owned(),
            record.offset,
            record.emission.entry.id.0,
            record.emission.source_check_resume.is_some(),
        );
        if self.records.get(&key).is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.record.emission.tier == record.emission.tier
                    && entry.record.emission.preferred_target == record.emission.preferred_target
                    && entry.record.emission.source_words == record.emission.source_words
                    && entry.record.emission.additional_sources
                        == record.emission.additional_sources
            })
        }) {
            return;
        }
        while self.count >= PREPARED_RECORDS || self.bytes + bytes > PREPARED_BYTES {
            let (_, (key, index)) = self.order.pop_first().expect("prepared eviction order");
            let entries = self.records.get_mut(&key).unwrap();
            let removed = entries.swap_remove(index);
            if let Some(moved) = entries.get(index) {
                self.order
                    .get_mut(&moved.touched)
                    .expect("prepared moved entry")
                    .1 = index;
            }
            self.bytes -= removed.bytes;
            self.count -= 1;
            if entries.is_empty() {
                self.records.remove(&key);
            }
            if let Some(keys) = self.loaded.remove(&key.0) {
                self.loaded_count -= keys.len();
            }
        }
        let stamp = self.next_stamp();
        let entries = self.records.entry(key.clone()).or_default();
        self.order.insert(stamp, (key, entries.len()));
        entries.push(Prepared {
            record: Arc::new(record),
            bytes,
            touched: stamp,
        });
        self.bytes += bytes;
        self.count += 1;
    }
}
