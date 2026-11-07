use super::*;
use std::{
    fs::File,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::atomic::{AtomicU64, Ordering},
};

mod lifetime;
mod rights;
mod transaction;

struct Fixture {
    table: Table,
    original: Arc<FileResource>,
}

impl Fixture {
    fn new() -> Self {
        let table = Table::seeded(10, 1, Arc::new(Self::content(b"seed"))).unwrap();
        let original = table.get(10).unwrap();
        Self { table, original }
    }

    fn opened_pair(bytes: &[u8]) -> (File, File) {
        let mut files = Self::opened(
            bytes,
            &[rustix::fs::OFlags::RDWR, rustix::fs::OFlags::RDONLY],
        )
        .into_iter();
        (files.next().unwrap().into(), files.next().unwrap().into())
    }

    fn opened(bytes: &[u8], modes: &[rustix::fs::OFlags]) -> Vec<OwnedFd> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "shim-resource-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut write = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        write.write_all(bytes).unwrap();
        let files = modes
            .iter()
            .map(|mode| {
                rustix::fs::open(
                    &path,
                    *mode | rustix::fs::OFlags::CLOEXEC,
                    rustix::fs::Mode::empty(),
                )
                .unwrap()
            })
            .collect();
        std::fs::remove_file(path).unwrap();
        files
    }

    fn content(bytes: &[u8]) -> OwnedFd {
        Self::opened_pair(bytes).0.into()
    }

    fn channel() -> (OwnedFd, UnixStream) {
        let (receiver, peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        (receiver.into(), peer)
    }

    fn closed(mut peer: UnixStream) {
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    fn bytes(resource: &FileResource, expected: &[u8]) {
        let mut bytes = vec![0; expected.len()];
        assert_eq!(
            rustix::io::pread(resource.file(), &mut bytes, 0).unwrap(),
            expected.len()
        );
        assert_eq!(&bytes, expected);
    }

    fn update(base_revision: u64) -> Update {
        Update {
            base_revision,
            revision: base_revision + 1,
            descriptors: Vec::new(),
            upsert: Vec::new(),
            removed: Vec::new(),
            retired: Vec::new(),
            files: Vec::new(),
        }
    }

    fn unchanged(&self) {
        assert!(Arc::ptr_eq(&self.original, &self.table.get(10).unwrap()));
        Self::bytes(&self.original, b"seed");
        assert_eq!(
            self.table.get(20).err().unwrap().raw_os_error(),
            Some(libc::EBADF)
        );
        // 真正提交同一序号，而不是只查看内部计数器。
        assert_eq!(self.table.updated(Self::update(0)).unwrap(), 1);
    }
}

#[test]
fn bootstrap_validates_identity_and_source_without_leaking_fd() {
    for (source, id) in [(i32::MAX as u64 + 1, 1), (10, 0)] {
        let (file, peer) = Fixture::channel();
        assert_eq!(
            Table::seeded(source, id, Arc::new(file))
                .err()
                .unwrap()
                .raw_os_error(),
            Some(libc::EINVAL)
        );
        Fixture::closed(peer);
    }
    for source in [0, i32::MAX as u64] {
        let table = Table::seeded(source, 1, Arc::new(Fixture::content(b"seed"))).unwrap();
        Fixture::bytes(&table.get(source).unwrap(), b"seed");
    }
}

#[test]
fn revision_gaps_and_wrong_bases_preserve_state_and_close_delivery() {
    for (base_revision, revision) in [(0, 2), (1, 2), (u64::MAX, u64::MAX)] {
        let fixture = Fixture::new();
        let (file, peer) = Fixture::channel();
        let update = Update {
            base_revision,
            revision,
            descriptors: vec![(2, 0, 0)],
            upsert: vec![(20, 2)],
            files: vec![file],
            ..Fixture::update(0)
        };
        assert!(matches!(
            fixture.table.updated(update),
            Err(UpdateError::OutOfSync)
        ));
        Fixture::closed(peer);
        fixture.unchanged();
    }
}

#[test]
fn stale_and_repeated_batches_acknowledge_current_revision_and_drop_fds() {
    let fixture = Fixture::new();
    assert_eq!(fixture.table.updated(Fixture::update(0)).unwrap(), 1);
    for revision in [0, 1] {
        let (file, peer) = Fixture::channel();
        // 已提交批次不能再按当前资源表重新导入或验证旧关联。
        let update = Update {
            base_revision: u64::MAX,
            revision,
            descriptors: vec![(1, 0, 0)],
            upsert: vec![(20, 999)],
            files: vec![file],
            ..Fixture::update(0)
        };
        assert_eq!(fixture.table.updated(update).unwrap(), 1);
        Fixture::closed(peer);
        assert!(Arc::ptr_eq(
            &fixture.original,
            &fixture.table.get(10).unwrap()
        ));
        assert!(fixture.table.get(20).is_err());
    }
    assert_eq!(fixture.table.updated(Fixture::update(1)).unwrap(), 2);
}

#[test]
fn dbus_error_names_keep_the_existing_interface_contract() {
    use zbus::DBusError;

    for (error, suffix) in [
        (UpdateError::OutOfSync, "OutOfSync"),
        (UpdateError::InvalidUpdate, "InvalidUpdate"),
        (UpdateError::Import("fstat".into()), "Import"),
    ] {
        assert_eq!(
            error.name().as_str(),
            format!("com.github.rosetta.Executor.Error.{suffix}")
        );
    }
}
