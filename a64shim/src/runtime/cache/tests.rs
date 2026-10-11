use super::*;
use crate::{arena::table::Geometry, translate::block};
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
        State {
            records: BTreeMap::new(),
            requested: HashMap::new(),
            loaded: HashMap::new(),
            loaded_count: 0,
            bytes: 0,
            count: 0,
            clock: 0,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
fn immutable_bundle_retains_complete_rebaseable_emissions() {
    let original = Fixture::record(0x10100, true);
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
        decoded.records[0].emission.relocations,
        original.emission.relocations
    );
    assert_eq!(
        decoded.records[0].emission.source_words,
        original.emission.source_words
    );
    decoded.records[0].emission.rebase(GuestPc(0x20100));
    decoded.records[0].emission.validate().unwrap();
    assert_eq!(
        decoded.records[0].emission.exits[0].target,
        crate::translate::ExitTarget::Syscall(GuestPc(0x20188))
    );
}
#[test]
fn compact_register_locations_reconstruct_all_registers() {
    use crate::{isa::Reg, translate::ValueLocation};
    let mut record = Fixture::record(0x10000, false);
    let recipe = record.emission.fault_recipes.first_mut().unwrap();
    recipe.registers[0] = ValueLocation::Constant(0xfedcba9876543210);
    recipe.registers[1] = ValueLocation::VectorLane {
        vector: 31,
        lane: 1,
    };
    recipe.registers[2] = ValueLocation::Image(24);
    recipe.registers[3] = ValueLocation::NativeStack(-32);
    recipe.registers[4] = ValueLocation::Biased {
        reg: Reg::X17,
        delta: -8192,
    };
    recipe.registers[5] = ValueLocation::Mapped(Reg::X16);
    recipe.registers[30] = ValueLocation::Hardware(Reg::X17);
    let bytes = postcard::to_stdvec(recipe).unwrap();
    let decoded: crate::translate::FaultRecipe = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, *recipe);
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
fn independent_runtimes_share_files_and_rebase_without_a_control_connection() {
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
                &words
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
                &words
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
                &changed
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
