//! 执行进程内的预备索引:已解码、等待导入的发射物,按字节与条数有界淘汰。
#![forbid(unsafe_code)]

use super::*;

pub(super) struct Prepared {
    pub(super) record: Record,
    pub(super) bytes: usize,
    pub(super) touched: u64,
}
impl Prepared {
    pub(super) fn size(record: &Record) -> usize {
        Self::emission_size(&record.emission)
    }
    pub(super) fn emission_size(e: &Emission) -> usize {
        std::mem::size_of::<Self>()
            + e.code.len() * 4
            + e.source_word_count() * 4
            + e.additional_sources.len() * std::mem::size_of::<crate::translate::SourceRange>()
            + e.relocations.len() * std::mem::size_of::<crate::translate::Relocation>()
            + e.exits.len() * std::mem::size_of::<crate::translate::Exit>()
            + e.fault_recipes
                .iter()
                .map(|recipe| {
                    std::mem::size_of::<crate::translate::FaultRecipe>()
                        + recipe.vector_spills.len() * std::mem::size_of::<(u8, u32)>()
                })
                .sum::<usize>()
    }
}
pub(super) struct State {
    pub(super) records: BTreeMap<(String, u16, u32, bool), Vec<Prepared>>,
    pub(super) requested: HashMap<String, Instant>,
    pub(super) loaded: HashMap<String, HashSet<String>>,
    pub(super) loaded_count: usize,
    pub(super) bytes: usize,
    pub(super) count: usize,
    pub(super) clock: u64,
}
impl State {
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
        let bytes = Prepared::size(&record);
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
            let oldest = self
                .records
                .iter()
                .flat_map(|(key, entries)| {
                    entries
                        .iter()
                        .enumerate()
                        .map(move |(index, entry)| (key, index, entry.touched))
                })
                .min_by_key(|(_, _, touched)| *touched)
                .map(|(key, index, _)| (key.clone(), index));
            let Some((key, index)) = oldest else {
                break;
            };
            let entries = self.records.get_mut(&key).unwrap();
            let removed = entries.swap_remove(index);
            self.bytes -= removed.bytes;
            self.count -= 1;
            if entries.is_empty() {
                self.records.remove(&key);
            }
            if let Some(keys) = self.loaded.remove(&key.0) {
                self.loaded_count -= keys.len();
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.records.entry(key).or_default().push(Prepared {
            record,
            bytes,
            touched: self.clock,
        });
        self.bytes += bytes;
        self.count += 1;
    }
}
