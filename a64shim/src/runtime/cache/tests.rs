use super::*;
use crate::{
    arena::table::Geometry,
    translate::{SourceRange, block},
};
use std::path::PathBuf;

struct Fixture {
    directory: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "a64shim-cache-tests-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&directory).unwrap();
        Self { directory }
    }
    fn cache(&self) -> CacheRuntime {
        CacheRuntime::start(self.directory.clone(), 1 << 40, 0, 0).unwrap()
    }
    fn wait(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "cache background did not finish");
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    fn record(pc: u64, checked: bool) -> Record {
        let mut words = vec![0xd503201f; 32];
        words.extend([0xd2800020, 0xd4000001]);
        let compile = if checked {
            block::compile_checked
        } else {
            block::compile
        };
        let mut emission = compile(
            GuestPc(pc),
            &words,
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap(),
        )
        .unwrap();
        emission.rebase(GuestPc(0));
        Record {
            offset: (pc & 4095) as u16,
            emission,
        }
    }
    fn state() -> State {
        State::default()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
fn immutable_bundle_retains_complete_rebaseable_emissions() {
    let mut original = Fixture::record(0x10100, true);
    original.emission.tier = CodeTier::Region;
    original.emission.preferred_target = Some(GuestPc(u64::MAX - 4095));
    original.emission.additional_sources = vec![
        SourceRange::new(GuestPc(0x2000), vec![0xd503201f; 2]),
        SourceRange::new(GuestPc(u64::MAX - 4095), vec![0xd503201f]),
    ];
    original.emission.instruction_budget += 3;
    let bundle = Bundle {
        records: vec![original.clone(), Fixture::record(0x10200, false)],
    };
    let bytes = bundle.encode().unwrap();
    let mut decoded = Bundle::decode(&bytes).unwrap();
    assert_eq!(decoded.records.len(), 2);
    assert_eq!(decoded.records[0].emission.code, original.emission.code);
    assert_eq!(
        decoded.records[0].emission.fault_recipes,
        original.emission.fault_recipes
    );
    assert_eq!(
        decoded.records[0].emission.recovery_states,
        original.emission.recovery_states
    );
    assert_eq!(
        decoded.records[0].emission.relocations,
        original.emission.relocations
    );
    assert_eq!(
        decoded.records[0].emission.source_words,
        original.emission.source_words
    );
    assert_eq!(decoded.records[0].emission.tier, CodeTier::Region);
    assert_eq!(
        decoded.records[0].emission.preferred_target,
        original.emission.preferred_target
    );
    assert_eq!(
        decoded.records[0].emission.additional_sources,
        original.emission.additional_sources
    );
    decoded.records[0].emission.rebase(GuestPc(0x20100));
    decoded.records[0].emission.validate().unwrap();
    assert_eq!(
        decoded.records[0].emission.exits[0].target,
        crate::translate::ExitTarget::Syscall(GuestPc(0x20188))
    );
    assert_eq!(
        decoded.records[0].emission.additional_sources[0].pc,
        GuestPc(0x22100)
    );
    assert_eq!(
        decoded.records[0].emission.additional_sources[1].pc,
        GuestPc(0x1f100)
    );
    assert_eq!(
        decoded.records[0].emission.preferred_target,
        Some(GuestPc(0x1f100))
    );
}
#[test]
fn compact_register_locations_reconstruct_all_registers() {
    use crate::{isa::Reg, translate::ValueLocation};
    let mut record = Fixture::record(0x10000, false);
    let state = record.emission.recovery_states.first_mut().unwrap();
    state.registers[0] = ValueLocation::Constant(0xfedcba9876543210);
    state.registers[1] = ValueLocation::VectorLane {
        vector: 31,
        lane: 1,
    };
    state.registers[2] = ValueLocation::Image(24);
    state.registers[3] = ValueLocation::NativeStack(-32);
    state.registers[4] = ValueLocation::Biased {
        reg: Reg::X17,
        delta: -8192,
    };
    state.registers[5] = ValueLocation::Mapped(Reg::X16);
    state.registers[30] = ValueLocation::Hardware(Reg::X17);
    let bytes = postcard::to_stdvec(state).unwrap();
    let decoded: crate::translate::RecoveryState = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, *state);
}

#[test]
fn cache_retains_shared_recovery_and_rejects_invalid_state_indices_and_locations() {
    let mut emission = block::compile(
        GuestPc(0x10000),
        &[0xf9400020; 64],
        EntryContract::canonical(None),
        Geometry::for_capacity(1 << 40).unwrap(),
    )
    .unwrap();
    emission.rebase(GuestPc(0));
    assert_eq!(emission.fault_recipes.len(), 64);
    assert_eq!(emission.recovery_states.len(), 1);
    let original = Record {
        offset: 0,
        emission,
    };
    let encode = |record| {
        Bundle {
            records: vec![record],
        }
        .encode()
        .unwrap()
    };
    let decoded = Bundle::decode(&encode(original.clone())).unwrap();
    assert_eq!(decoded.records[0].emission.recovery_states.len(), 1);
    assert_eq!(
        decoded.records[0].emission.fault_recipes,
        original.emission.fault_recipes
    );
    for variation in 0..5 {
        let mut invalid = original.clone();
        match variation {
            0 => invalid.emission.fault_recipes[63].state_index = 1,
            1 => invalid.emission.recovery_states.clear(),
            2 => {
                invalid.emission.recovery_states[0].sp =
                    crate::translate::ValueLocation::VectorLane {
                        vector: 32,
                        lane: 0,
                    };
            }
            3 => {
                invalid.emission.recovery_states[0].registers[0] =
                    crate::translate::ValueLocation::Mapped(crate::isa::Reg::ZERO);
            }
            4 => {
                invalid.emission.recovery_states[0].vector_spills = vec![(0, 0), (0, 16)];
            }
            _ => unreachable!(),
        }
        assert!(Bundle::decode(&encode(invalid)).is_err());
    }
}
#[test]
fn prepared_records_are_bounded_and_distinguish_entry_policy() {
    let mut state = Fixture::state();
    for i in 0..PREPARED_RECORDS + 8 {
        state.insert(&format!("group-{i}"), Fixture::record(0x10000, false));
    }
    assert_eq!(state.count, PREPARED_RECORDS);
    assert!(state.bytes <= PREPARED_BYTES);
    assert!(!state.records.contains_key(&("group-0".into(), 0, 0, false)));
    state.insert("last", Fixture::record(0x10000, false));
    state.insert("last", Fixture::record(0x10000, true));
    assert!(state.records.contains_key(&("last".into(), 0, 0, false)));
    assert!(state.records.contains_key(&("last".into(), 0, 0, true)));
}

#[test]
fn prepared_lru_preserves_variants_after_swap_removal_and_stamp_renumbering() {
    let mut state = Fixture::state();
    let key = ("variants".to_owned(), 0, 0, false);
    let mut record = Fixture::record(0x10000, false);
    record.emission.tier = CodeTier::Region;
    for target in [0x2000, 0x2004, 0x2008] {
        record.emission.preferred_target = Some(GuestPc(target));
        state.insert("variants", record.clone());
    }
    for index in 3..PREPARED_RECORDS {
        state.insert(&format!("fill-{index}"), Fixture::record(0x10000, false));
    }
    let variants: Vec<_> = state.records[&key]
        .iter()
        .map(|item| Arc::clone(&item.record))
        .collect();
    state.touch(&key, &variants[0]);
    state.clock = u64::MAX;
    state.touch(&key, &variants[2]);
    state.insert("new", Fixture::record(0x10000, false));
    assert_eq!(state.records[&key].len(), 2);
    assert!(
        state.records[&key]
            .iter()
            .all(|item| !Arc::ptr_eq(&item.record, &variants[1]))
    );
    // C由尾部搬到B的位置，随后touch必须更新同一条记录的顺序。
    state.touch(&key, &variants[2]);
    for index in 0..PREPARED_RECORDS {
        let oldest = state
            .records
            .values()
            .flat_map(|items| items.iter())
            .min_by_key(|item| item.touched)
            .unwrap();
        let oldest = Arc::clone(&oldest.record);
        state.insert(
            &format!("replacement-{index}"),
            Fixture::record(0x10000, false),
        );
        assert!(
            !state
                .records
                .values()
                .flat_map(|items| items.iter())
                .any(|item| Arc::ptr_eq(&item.record, &oldest))
        );
        assert_eq!(state.count, PREPARED_RECORDS);
        assert_eq!(
            state.bytes,
            state
                .records
                .values()
                .flat_map(|items| items.iter())
                .map(|item| item.bytes)
                .sum()
        );
    }
}

#[test]
fn candidate_snapshot_survives_eviction_without_touching_a_replacement() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let record = Fixture::record(0x10000, false);
    let key = ("source".to_owned(), 0, 0, false);
    cache.state.lock().unwrap().insert("source", record.clone());
    let original = Arc::clone(&cache.state.lock().unwrap().records[&key][0].record);
    let imported = cache
        .candidate(
            "source",
            GuestPc(0x20000),
            EntryContract::canonical(None),
            false,
            &record.emission.source_words,
            |emission| {
                let mut state = cache
                    .state
                    .try_lock()
                    .expect("source validation must run outside State lock");
                *state = State::default();
                state.insert("source", record.clone());
                assert!(!Arc::ptr_eq(&original, &state.records[&key][0].record));
                assert_eq!(emission.guest_pc, GuestPc(0x20000));
                true
            },
        )
        .unwrap();
    assert_eq!(imported.source_words, record.emission.source_words);
    // 新旧记录的逻辑键与stamp完全相同，只有Arc身份能区分。
    assert_eq!(cache.state.lock().unwrap().clock, 1);
}

#[test]
fn batch_snapshot_filters_outside_the_lock_before_applying_the_result_limit() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    for offset in 0..MAX_RECORDS + 8 {
        cache
            .state
            .lock()
            .unwrap()
            .insert("batch", Fixture::record(0x10000 + offset as u64 * 4, false));
    }
    let candidates = cache.candidates("batch", GuestPc(0x20000), |pc, _| {
        drop(
            cache
                .state
                .try_lock()
                .expect("needed callback must run outside State lock"),
        );
        pc.0 >= 0x20020
    });
    assert_eq!(candidates.len(), MAX_RECORDS);
    assert_eq!(candidates[0].guest_pc, GuestPc(0x20020));
    assert_eq!(candidates[MAX_RECORDS - 1].guest_pc, GuestPc(0x2011c));
}

#[test]
fn prepared_identity_and_budget_cover_auxiliary_sources_and_tier() {
    let mut state = Fixture::state();
    let plain = Fixture::record(0x10000, false);
    let mut region = plain.clone();
    region.emission.tier = CodeTier::Region;
    region.emission.additional_sources =
        vec![SourceRange::new(GuestPc(0x2000), vec![0xd503201f; 17])];
    region.emission.instruction_budget += 17;
    let mut changed = region.clone();
    changed.emission.additional_sources[0].words[0] ^= 1;
    assert_eq!(
        Prepared::size(&region, "source") - Prepared::size(&plain, "source"),
        std::mem::size_of::<SourceRange>() + 17 * 4,
    );
    for record in [&plain, &region, &changed, &region] {
        state.insert("source", record.clone());
    }
    assert_eq!(state.count, 3);
    assert_eq!(
        state.bytes,
        Prepared::size(&plain, "source")
            + Prepared::size(&region, "source")
            + Prepared::size(&changed, "source")
    );
}

#[test]
fn stale_auxiliary_candidate_is_skipped_before_trying_the_next_record() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let mut stale = Fixture::record(0x10000, false);
    stale.emission.tier = CodeTier::Region;
    stale.emission.additional_sources = vec![SourceRange::new(GuestPc(0x2000), vec![0xd503201f])];
    stale.emission.instruction_budget += 1;
    let mut valid = stale.clone();
    valid.emission.additional_sources[0] = SourceRange::new(GuestPc(0x2000), vec![0xd503203f]);
    {
        let mut state = cache.state.lock().unwrap();
        state.insert("source", stale.clone());
        state.insert("source", valid.clone());
    }
    let mut checked = 0;
    let imported = cache
        .candidate(
            "source",
            GuestPc(0x20000),
            EntryContract::canonical(None),
            false,
            &valid.emission.source_words,
            |emission| {
                checked += 1;
                let source = &emission.additional_sources[0];
                assert_eq!(source.pc, GuestPc(0x22000));
                source.words == valid.emission.additional_sources[0].words
            },
        )
        .unwrap();
    assert_eq!(checked, 2);
    assert_eq!(
        imported.additional_sources[0].words,
        valid.emission.additional_sources[0].words
    );
}

#[test]
fn same_sources_with_distinct_preferred_targets_remain_separate_candidates() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let mut first = Fixture::record(0x10000, false);
    first.emission.tier = CodeTier::Region;
    first.emission.preferred_target = Some(GuestPc(0x2000));
    first.emission.additional_sources =
        vec![SourceRange::new(GuestPc(0x2000), vec![0xd503201f; 4])];
    first.emission.instruction_budget += 4;
    let mut second = first.clone();
    second.emission.preferred_target = Some(GuestPc(0x2004));
    {
        let mut state = cache.state.lock().unwrap();
        for record in [&first, &second, &first] {
            state.insert("source", record.clone());
        }
        assert_eq!(state.count, 2);
    }
    let mut checked = 0;
    let imported = cache
        .candidate(
            "source",
            GuestPc(0x20000),
            EntryContract::canonical(None),
            false,
            &first.emission.source_words,
            |emission| {
                checked += 1;
                emission.preferred_target == Some(GuestPc(0x22004))
            },
        )
        .unwrap();
    assert_eq!(checked, 2);
    assert_eq!(imported.preferred_target, Some(GuestPc(0x22004)));
    assert_eq!(imported.additional_sources[0].pc, GuestPc(0x22000));
}

#[test]
fn cached_regions_precede_plain_entries_and_can_be_rejected_by_runtime_policy() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let plain = Fixture::record(0x10000, false);
    let mut region = Fixture::record(0x10000, true);
    region.emission.tier = CodeTier::Region;
    region.emission.additional_sources = vec![SourceRange::new(GuestPc(0x2000), vec![0xd503201f])];
    region.emission.instruction_budget += 1;
    {
        let mut state = cache.state.lock().unwrap();
        state.insert("source", plain.clone());
        state.insert("source", region);
    }
    let candidate = |accept_region| {
        cache
            .candidate(
                "source",
                GuestPc(0x20000),
                EntryContract::canonical(None),
                false,
                &plain.emission.source_words,
                |emission| accept_region || emission.tier != CodeTier::Region,
            )
            .unwrap()
    };
    assert_eq!(candidate(true).tier, CodeTier::Region);
    assert_eq!(candidate(false).tier, CodeTier::Plain);
    let candidates = cache.candidates("source", GuestPc(0x20000), |_, _| true);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].tier, CodeTier::Region);
    assert_eq!(candidates[1].tier, CodeTier::Plain);
    let excluded = cache.candidates("source", GuestPc(0x20000), |pc, contract| {
        assert_eq!(pc, GuestPc(0x20000));
        assert_eq!(contract, EntryContract::canonical(None).id);
        false
    });
    assert!(excluded.is_empty());
}

#[test]
fn transient_profiling_code_is_neither_prepared_nor_persisted() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let mut record = Fixture::record(0x10000, false);
    record.emission.tier = CodeTier::Profiling;
    let mut state = Fixture::state();
    state.insert("profile", record.clone());
    assert_eq!(state.count, 0);
    let bytes = Bundle {
        records: vec![record.clone()],
    }
    .encode()
    .unwrap();
    assert!(Bundle::decode(&bytes).is_err());
    cache.store("profile", &Arc::new(record.emission));
    assert_eq!(cache.queued.load(Ordering::Acquire), 0);
    assert_eq!(cache.state.lock().unwrap().count, 0);
}

#[test]
fn region_admission_counts_all_actual_sources() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let mut emission = block::compile(
        GuestPc(0x10000),
        &[0xd4000001],
        EntryContract::canonical(None),
        Geometry::for_capacity(1 << 40).unwrap(),
    )
    .unwrap();
    emission.tier = CodeTier::Region;
    emission.additional_sources = vec![SourceRange::new(
        GuestPc(0x20000),
        vec![0xd503201f; MIN_SOURCE_WORDS],
    )];
    emission.instruction_budget = emission.source_word_count() as u32;
    assert!(!CacheRuntime::admitted(emission.source_words.len()));
    assert!(CacheRuntime::admitted(emission.source_word_count()));
    cache.store("region", &Arc::new(emission));
    Fixture::wait(|| CacheRuntime::probe_persisted(&fixture.directory, "region") == 1);
}
#[test]
fn malformed_or_oversized_bundles_do_not_become_prepared_entries() {
    assert!(Bundle::decode(&[]).is_err());
    assert!(Bundle::decode(&vec![0; MAX_BYTES + 1]).is_err());
    let mut record = Fixture::record(0x10000, false);
    record.emission.body_offset = u32::MAX;
    let bytes = Bundle {
        records: vec![record],
    }
    .encode()
    .unwrap();
    assert!(Bundle::decode(&bytes).is_err());
}

#[test]
fn independent_runtimes_share_blobs_and_rebase_without_a_control_connection() {
    let fixture = Fixture::new();
    let producer = fixture.cache();
    let mut original = Fixture::record(0x10000, false).emission;
    original.rebase(GuestPc(0x10000));
    let words = original.source_words.clone();
    let group = producer.group(0x1234, 1024);
    producer.store(&group, &Arc::new(original.clone()));
    Fixture::wait(|| CacheRuntime::probe_persisted(&fixture.directory, &group) == 1);
    producer.stop();
    let consumer = fixture.cache();
    consumer.prefetch(&group);
    Fixture::wait(|| {
        consumer
            .candidate(
                &group,
                GuestPc(0x20000),
                EntryContract::canonical(None),
                false,
                &words,
                |_| true,
            )
            .is_some()
    });
    let imported = consumer
        .candidate(
            &group,
            GuestPc(0x20000),
            EntryContract::canonical(None),
            false,
            &words,
            |_| true,
        )
        .unwrap();
    assert_eq!(imported.code, original.code);
    assert_eq!(imported.source_words, original.source_words);
    assert_eq!(
        imported.exits[0].target,
        crate::translate::ExitTarget::Syscall(GuestPc(0x20088))
    );
    assert!(
        consumer
            .candidate(
                &group,
                GuestPc(0x20000),
                EntryContract::canonical(None),
                true,
                &words,
                |_| true,
            )
            .is_none()
    );
    assert!(
        consumer
            .candidate(
                &consumer.group(0x5678, 1024),
                GuestPc(0x20000),
                EntryContract::canonical(None),
                false,
                &words,
                |_| true,
            )
            .is_none()
    );
    let mut changed = words;
    changed[0] ^= 1;
    assert!(
        consumer
            .candidate(
                &group,
                GuestPc(0x20000),
                EntryContract::canonical(None),
                false,
                &changed,
                |_| true,
            )
            .is_none()
    );
    consumer.stop();
    assert_eq!(CacheRuntime::probe_persisted(&fixture.directory, &group), 1);
}

#[test]
fn loaded_package_bookkeeping_is_bounded_and_deduplicated() {
    let mut state = Fixture::state();
    for index in 0..PREPARED_RECORDS * 2 {
        state.mark_loaded(format!("group-{}", index % 3), format!("key-{index}"));
        assert!(state.loaded_count <= PREPARED_RECORDS);
    }
    assert_eq!(
        state.loaded_count,
        state.loaded.values().map(HashSet::len).sum()
    );
    state.mark_loaded("same".into(), "key".into());
    let count = state.loaded_count;
    state.mark_loaded("same".into(), "key".into());
    assert_eq!(state.loaded_count, count);
}

#[test]
fn incompatible_compilation_conditions_use_different_groups() {
    let fixture = Fixture::new();
    let original = fixture.cache();
    let geometry = CacheRuntime::start(fixture.directory.clone(), 1 << 41, 0, 0).unwrap();
    let cpu = CacheRuntime::start(fixture.directory.clone(), 1 << 40, 1, 0).unwrap();
    assert_ne!(original.group(1, 1024), geometry.group(1, 1024));
    assert_ne!(original.group(1, 1024), cpu.group(1, 1024));
}

#[test]
fn idle_stop_wakes_the_background_and_invalid_paths_fail() {
    let fixture = Fixture::new();
    let cache = fixture.cache();
    let start = Instant::now();
    cache.stop();
    cache.stop();
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(CacheRuntime::start("relative".into(), 1 << 40, 0, 0).is_err());
}
