use super::*;

struct Sentry {
    reports: Arc<Mutex<Vec<[u32; 3]>>>,
}

#[zbus::interface(name = "com.github.rosetta.SentryControl")]
impl Sentry {
    fn fd_snapshot(&self, soft_limit: u32, open_count: u32, reserve: u32) {
        self.reports
            .lock()
            .unwrap()
            .push([soft_limit, open_count, reserve]);
    }
}

impl Fixture {
    pub(super) fn connect(socket: UnixStream) -> (zbus::Connection, Arc<Mutex<Vec<[u32; 3]>>>) {
        let reports = Arc::new(Mutex::new(Vec::new()));
        // block_on 返回后由 zruntime 的辅助线程继续驱动连接，供 executor 反向上报。
        let client = Self::within("Hosted External P2P/initial pressure report", async {
            let runtime = zruntime::SharedRuntime::current().unwrap();
            let client = zbus::connection::Builder::unix_stream(socket)
                .p2p()
                .auth_mechanism(zbus::connection::AuthMechanism::External)
                .serve_at(
                    "/com/github/rosetta/Sentry",
                    Sentry {
                        reports: Arc::clone(&reports),
                    },
                )
                .build()
                .await
                .unwrap();
            loop {
                if let Some([limit, count, reserve]) = reports.lock().unwrap().first().copied() {
                    assert!(limit <= i32::MAX as u32);
                    assert!(count > 0);
                    assert_eq!(reserve, 64);
                    break;
                }
                runtime.sleep(Duration::from_millis(1)).await;
            }
            client
        });
        (client, reports)
    }

    fn within<F: std::future::Future>(stage: &str, future: F) -> F::Output {
        zruntime::block_on(async {
            zruntime::SharedRuntime::current()
                .unwrap()
                .timeout(Duration::from_secs(5), future)
                .await
                .unwrap_or_else(|_| panic!("{stage} deadline"))
        })
    }

    pub(super) fn import_file(&self) {
        let copy = rustix::io::fcntl_dupfd_cloexec(&self.extra.fd, 0).unwrap();
        self.import_files(0, 1, vec![(2, 11, 0, copy)]);
    }

    pub fn import_files(
        &self,
        base_revision: u64,
        revision: u64,
        entries: Vec<(u64, u64, u32, OwnedFd)>,
    ) {
        let mut descriptors = Vec::with_capacity(entries.len());
        let mut upsert = Vec::with_capacity(entries.len());
        let mut files = Vec::with_capacity(entries.len());
        for (index, (descriptor_id, file_id, flags, fd)) in entries.into_iter().enumerate() {
            descriptors.push((descriptor_id, index as u32, flags));
            upsert.push((file_id, descriptor_id));
            files.push(zbus::OwnedFd::from(fd));
        }
        let body = (
            base_revision,
            revision,
            descriptors,
            upsert,
            Vec::<u64>::new(),
            Vec::<u64>::new(),
            files,
        );
        Self::within("Hosted FilesUpdated", async {
            let reply = self
                .client
                .call_method(
                    None::<&str>,
                    "/com/github/rosetta/Executor",
                    Some("com.github.rosetta.ExecutorControl"),
                    "FilesUpdated",
                    &body,
                )
                .await
                .unwrap();
            assert_eq!(reply.body().deserialize::<u64>().unwrap(), revision);
        });
    }
}
