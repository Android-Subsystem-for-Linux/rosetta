use super::*;
use crate::{arena::table::Geometry, translate::block};
struct Fixture;
impl Fixture {
    async fn peers() -> (zbus::Connection, zbus::Connection) {
        let (server, client) = std::os::unix::net::UnixStream::pair().unwrap();
        let (server, client) = futures_lite::future::zip(
            zbus::connection::Builder::async_io_unix_stream(server)
                .p2p()
                .server(zbus::Guid::generate())
                .unwrap()
                .build(),
            zbus::connection::Builder::async_io_unix_stream(client)
                .p2p()
                .build(),
        )
        .await;
        (server.unwrap(), client.unwrap())
    }
    /// 本进程中指向 `file` 同一 inode 的描述符数。并行运行的其他测试也在
    /// 开关 FD,只数 payload 的副本才能判断迟到回复是否留下了引用。
    fn copies(file: &std::os::fd::OwnedFd) -> usize {
        use std::os::unix::fs::MetadataExt;
        let target = rustix::fs::fstat(file).unwrap();
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| std::fs::metadata(entry.path()).ok())
            .filter(|meta| meta.dev() == target.st_dev && meta.ino() == target.st_ino)
            .count()
    }
    fn fd_paths() -> Vec<(String, std::path::PathBuf)> {
        let mut paths: Vec<_> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                std::fs::read_link(entry.path())
                    .ok()
                    .map(|path| (entry.file_name().to_string_lossy().into_owned(), path))
            })
            .collect();
        paths.sort();
        paths
    }
    async fn same_copies(file: &std::os::fd::OwnedFd, expected: usize) {
        let start = Instant::now();
        loop {
            let actual = Self::copies(file);
            if actual == expected {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "late cache reply retained an FD: expected {expected}, got {actual}, {:?}",
                Self::fd_paths()
            );
            async_io::Timer::after(Duration::from_millis(4)).await;
        }
    }
    async fn reply(
        connection: &zbus::Connection,
        request: &zbus::Message,
        file: Option<&std::os::fd::OwnedFd>,
    ) {
        let entries = if file.is_some() {
            vec![(0u32, "group", "late", 0u32, 0u64, 4u64)]
        } else {
            Vec::new()
        };
        let results = if file.is_some() {
            vec![(0u8, 1u32)]
        } else {
            vec![(1u8, 0u32)]
        };
        connection
            .reply(
                &request.header(),
                &(
                    results,
                    entries,
                    file.into_iter()
                        .map(zbus::zvariant::Fd::from)
                        .collect::<Vec<_>>(),
                ),
            )
            .await
            .unwrap();
    }
    async fn healthy(
        client: &zbus::Connection,
        server: &zbus::Connection,
        requests: &mut zbus::MessageStream,
    ) {
        use futures_lite::StreamExt;
        let stop = AtomicBool::new(false);
        let queries = (vec![("group", "late")],);
        let (reply, ()) =
            futures_lite::future::zip(CacheRuntime::call(client, &stop, "Load", &queries), async {
                let request = requests.next().await.unwrap().unwrap();
                Self::reply(server, &request, None).await;
            })
            .await;
        drop(reply.unwrap());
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
            loaded: HashSet::new(),
            bytes: 0,
            count: 0,
            clock: 0,
        }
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
fn cache_deadline_stop_and_late_reply_release_fds() {
    use futures_lite::StreamExt;
    futures_lite::future::block_on(futures_lite::future::race(
        async {
            let (server, client) = Fixture::peers().await;
            let mut requests = zbus::MessageStream::from(&server);
            let file = sys::cache_payload(b"late").unwrap();
            let stop = AtomicBool::new(false);
            let queries = (vec![("group", "late")],);
            // 先预热连接、定时器反应器和普通的带 FD 回复。
            let (reply, ()) = futures_lite::future::zip(
                CacheRuntime::call(&client, &stop, "Load", &queries),
                async {
                    let request = requests.next().await.unwrap().unwrap();
                    Fixture::reply(&server, &request, Some(&file)).await;
                },
            )
            .await;
            drop(reply.unwrap());
            async_io::Timer::after(Duration::from_millis(4)).await;
            let before = Fixture::copies(&file);
            for _ in 0..64 {
                let (result, ()) = futures_lite::future::zip(
                    CacheRuntime::call(&client, &stop, "Load", &queries),
                    async {
                        let request = requests.next().await.unwrap().unwrap();
                        async_io::Timer::after(CALL_TIMEOUT + Duration::from_millis(20)).await;
                        Fixture::reply(&server, &request, Some(&file)).await;
                    },
                )
                .await;
                assert!(matches!(result,Err(zbus::Error::Failure(reason))
                if reason=="cache request deadline exceeded"));
                // 同一 socket 上不带 FD 的回复排在迟到回复之后,说明接收已经
                // 完成,此时再统计 recvmsg 的临时 FD 才准确。
                Fixture::healthy(&client, &server, &mut requests).await;
                Fixture::same_copies(&file, before).await;
            }
            let connected = client.clone();
            let cache =
                CacheRuntime::spawn(Arc::new(Ledger::default()), 1 << 40, 0, 0, move |_| {
                    Some(connected)
                })
                .unwrap();
            cache.prefetch("stop-in-flight");
            let request = requests.next().await.unwrap().unwrap();
            let start = Instant::now();
            cache.stop();
            assert!(
                start.elapsed() < CALL_TIMEOUT,
                "stop waited for the RPC deadline"
            );
            Fixture::reply(&server, &request, Some(&file)).await;
            Fixture::healthy(&client, &server, &mut requests).await;
            Fixture::same_copies(&file, before).await;
            let connected = client.clone();
            let idle = CacheRuntime::spawn(Arc::new(Ledger::default()), 1 << 40, 0, 0, move |_| {
                Some(connected)
            })
            .unwrap();
            async_io::Timer::after(Duration::from_millis(10)).await;
            let start = Instant::now();
            idle.stop();
            assert!(
                start.elapsed() < CALL_TIMEOUT,
                "idle cache thread did not wake on stop"
            );
        },
        async {
            async_io::Timer::after(Duration::from_secs(20)).await;
            panic!("cache cancellation probe did not complete");
        },
    ));
}
#[test]
fn ledger_precedes_content_and_queued_local_records_are_already_prepared() {
    use futures_lite::StreamExt;
    futures_lite::future::block_on(async {
        let (server, client) = Fixture::peers().await;
        let mut requests = zbus::MessageStream::from(&server);
        let ready = Arc::new(std::sync::Barrier::new(2));
        let worker = Arc::clone(&ready);
        let cache = CacheRuntime::spawn(Arc::new(Ledger::default()), 1 << 40, 0, 0, move |_| {
            worker.wait();
            Some(client)
        })
        .unwrap();
        let record = Fixture::record(0x10000, false);
        let words = record.emission.source_words.clone();
        cache.prefetch("order");
        cache.store("order", &Arc::new(record.emission));
        ready.wait();
        let ledger = requests.next().await.unwrap().unwrap();
        assert_eq!(ledger.header().member().unwrap().as_str(), "Ledger");
        server
            .reply(
                &ledger.header(),
                &(1u64, true, vec![("order", "existing", 4u64)]),
            )
            .await
            .unwrap();
        let fetch = requests.next().await.unwrap().unwrap();
        assert_eq!(fetch.header().member().unwrap().as_str(), "Load");
        assert!(
            cache
                .candidate(
                    "order",
                    GuestPc(0x10000),
                    EntryContract::canonical(None),
                    false,
                    &words
                )
                .is_some()
        );
        Fixture::reply(&server, &fetch, None).await;
        let publish = requests.next().await.unwrap().unwrap();
        assert_eq!(publish.header().member().unwrap().as_str(), "Store");
        server.reply(&publish.header(), &vec![0u8]).await.unwrap();
        cache.stop();
    });
}

#[test]
fn ledger_installs_full_and_applies_whole_continuous_intervals() {
    let ledger = Ledger::default();
    assert!(matches!(
        ledger.updated(1, 2, true, vec![], vec![]),
        Err(LedgerError::NotReady)
    ));
    ledger.install(10, true, vec![("g".into(), "a".into(), 3)]);
    assert_eq!(
        ledger
            .updated(
                10,
                12,
                true,
                vec![("g".into(), "b".into(), 4), ("h".into(), "c".into(), 5)],
                vec![("g".into(), "a".into())]
            )
            .unwrap(),
        12
    );
    let queries = ledger.queries(&["g".into(), "h".into()], &HashSet::new());
    assert_eq!(
        queries,
        vec![("g".into(), "b".into(), 4), ("h".into(), "c".into(), 5)]
    );
    // 迟到的旧重复批次既不能撤销删除,也不能加回过期内容。
    assert_eq!(
        ledger
            .updated(10, 12, false, vec![("g".into(), "stale".into(), 6)], vec![])
            .unwrap(),
        12
    );
    assert_eq!(
        ledger.queries(&["g".into(), "h".into()], &HashSet::new()),
        queries
    );
}
#[test]
fn ledger_gap_schedules_full_without_mutating_old_contents() {
    let ledger = Ledger::default();
    let (sender, receiver) = mpsc::sync_channel(1);
    *ledger.wake.lock().unwrap() = Some(sender);
    ledger.install(10, true, vec![("g".into(), "a".into(), 3)]);
    assert!(matches!(
        ledger.updated(11, 12, true, vec![("g".into(), "b".into(), 4)], vec![]),
        Err(LedgerError::OutOfSync)
    ));
    assert!(ledger.resync.load(Ordering::Acquire));
    assert!(matches!(receiver.try_recv(), Ok(Command::Updated)));
    assert!(ledger.queries(&["g".into()], &HashSet::new()).is_empty());
    assert_eq!(ledger.directory.lock().unwrap().entries["g"]["a"], 3);
    ledger.install(12, true, vec![("g".into(), "b".into(), 4)]);
    assert_eq!(
        ledger.queries(&["g".into()], &HashSet::new()),
        vec![("g".into(), "b".into(), 4)]
    );
    assert!(!ledger.resync.load(Ordering::Acquire));
}
#[test]
fn ledger_wakeup_is_bounded_and_excludes_already_prepared_content() {
    let ledger = Ledger::default();
    let (sender, receiver) = mpsc::sync_channel(1);
    *ledger.wake.lock().unwrap() = Some(sender);
    ledger.install(1, true, vec![]);
    for revision in 2..=100 {
        ledger
            .updated(
                revision - 1,
                revision,
                true,
                vec![("g".into(), format!("key-{revision}"), 4)],
                vec![],
            )
            .unwrap();
    }
    assert!(matches!(receiver.try_recv(), Ok(Command::Updated)));
    assert!(receiver.try_recv().is_err());
    let loaded = HashSet::from([("g".into(), "key-2".into())]);
    let queries = ledger.queries(&["g".into()], &loaded);
    assert_eq!(queries.len(), 98);
    assert!(!queries.iter().any(|(_, key, _)| key == "key-2"));
    ledger.updated(100, 101, false, vec![], vec![]).unwrap();
    assert!(ledger.queries(&["g".into()], &HashSet::new()).is_empty());
}
