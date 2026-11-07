use super::*;

struct Sentry {
    reports: Arc<Mutex<Vec<[u32; 3]>>>,
}

#[zbus::interface(name = "com.github.rosetta.SentryControl")]
impl Sentry {
    fn resource_pressure_changed(&self, soft_limit: u32, open_count: u32, reserve: u32) {
        self.reports
            .lock()
            .unwrap()
            .push([soft_limit, open_count, reserve]);
    }
}

impl Fixture {
    pub(super) fn connect(socket: UnixStream) -> (zbus::Connection, Arc<Mutex<Vec<[u32; 3]>>>) {
        let reports = Arc::new(Mutex::new(Vec::new()));
        let client = futures_lite::future::block_on(futures_lite::future::race(
            async {
                let client = zbus::connection::Builder::async_io_unix_stream(socket)
                    .p2p()
                    .auth_mechanism(zbus::AuthMechanism::External)
                    .serve_at(
                        "/com/github/rosetta/Sentry",
                        Sentry {
                            reports: Arc::clone(&reports),
                        },
                    )
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                loop {
                    if let Some([limit, count, reserve]) = reports.lock().unwrap().first().copied()
                    {
                        assert!(limit <= i32::MAX as u32);
                        assert!(count > 0);
                        assert_eq!(reserve, 64);
                        break;
                    }
                    async_io::Timer::after(Duration::from_millis(1)).await;
                }
                client
            },
            async {
                async_io::Timer::after(Duration::from_secs(5)).await;
                panic!("Hosted External P2P/initial pressure report deadline")
            },
        ));
        (client, reports)
    }

    pub(super) fn import_file(&self) {
        let copy = rustix::io::fcntl_dupfd_cloexec(&self.extra.fd, 0).unwrap();
        let body = (
            0u64,
            1u64,
            vec![(2u64, 0u32, 0u32)],
            vec![(11u64, 2u64)],
            Vec::<u64>::new(),
            Vec::<u64>::new(),
            vec![zbus::zvariant::OwnedFd::from(copy)],
        );
        futures_lite::future::block_on(futures_lite::future::race(
            async {
                let reply = self
                    .client
                    .call_method(
                        None::<&str>,
                        "/com/github/rosetta/Executor",
                        Some("com.github.rosetta.MappingControl"),
                        "FilesUpdated",
                        &body,
                    )
                    .await
                    .unwrap();
                assert_eq!(reply.body().deserialize::<u64>().unwrap(), 1);
            },
            async {
                async_io::Timer::after(Duration::from_secs(5)).await;
                panic!("Hosted FilesUpdated deadline")
            },
        ));
    }
}
