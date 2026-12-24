use super::*;
use rustix::fs::OFlags;

#[test]
fn access_rights_follow_each_open_description_including_path_only() {
    let modes = [
        (OFlags::RDONLY, true, false),
        (OFlags::WRONLY, false, true),
        (OFlags::RDWR, true, true),
        (OFlags::PATH, false, false),
    ];
    let flags: Vec<_> = modes.iter().map(|entry| entry.0).collect();
    for ((mode, readable, writable), file) in modes.into_iter().zip(Fixture::opened(b"X", &flags)) {
        let table = Table::seeded(10, 1, Arc::new(file)).unwrap();
        let resource = table.get(10).unwrap();
        assert_eq!(resource.readable(), readable, "mode={mode:?}");
        assert_eq!(resource.writable(), writable, "mode={mode:?}");
        let read = rustix::io::pread(resource.file(), &mut [0], 0);
        if readable {
            assert_eq!(read.unwrap(), 1);
        } else {
            assert_eq!(read.unwrap_err(), rustix::io::Errno::BADF);
        }
        let write = rustix::io::pwrite(resource.file(), b"Y", 0);
        if writable {
            assert_eq!(write.unwrap(), 1);
        } else {
            assert_eq!(write.unwrap_err(), rustix::io::Errno::BADF);
        }
    }
}

#[test]
fn mutable_file_status_does_not_change_imported_access_rights() {
    let modes = [OFlags::RDONLY, OFlags::WRONLY, OFlags::RDWR];
    let flags = modes.map(|mode| mode | OFlags::NONBLOCK);
    for (mode, file) in modes.into_iter().zip(Fixture::opened(b"X", &flags)) {
        let file = Arc::new(file);
        let table = Table::seeded(10, 1, Arc::clone(&file)).unwrap();
        let resource = table.get(10).unwrap();
        let initial = rustix::fs::fcntl_getfl(&file).unwrap();
        for status in [OFlags::NONBLOCK | OFlags::APPEND, OFlags::empty()] {
            rustix::fs::fcntl_setfl(
                &file,
                (initial & !(OFlags::NONBLOCK | OFlags::APPEND)) | status,
            )
            .unwrap();
            assert_eq!(
                rustix::fs::fcntl_getfl(&file).unwrap() & (OFlags::NONBLOCK | OFlags::APPEND),
                status
            );
            assert_eq!(resource.readable(), mode != OFlags::WRONLY);
            assert_eq!(resource.writable(), mode != OFlags::RDONLY);
            assert!(Arc::ptr_eq(resource.file(), &file));
        }
    }
}

#[test]
fn invalid_access_mode_preserves_errno_and_does_not_publish_a_partial_batch() {
    // Linux 的模式 3 能打开描述符但不允许读写；不能误认为 O_RDWR。
    let mut files = Fixture::opened(b"invalid", &[OFlags::ACCMODE, OFlags::ACCMODE]);
    let file = Arc::new(files.pop().unwrap());
    let error = Table::seeded(10, 1, Arc::clone(&file)).err().unwrap();
    assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    assert_eq!(Arc::strong_count(&file), 1);

    let fixture = Fixture::new();
    let (valid, peer) = Fixture::channel();
    let error = fixture
        .table
        .updated(Update {
            descriptors: vec![(2, 0, 0), (3, 1, 0)],
            upsert: vec![(20, 2), (21, 3)],
            files: vec![valid, files.pop().unwrap()],
            ..Fixture::update(0)
        })
        .unwrap_err();
    match error {
        UpdateError::Import(message) => {
            assert_eq!(
                message,
                io::Error::from_raw_os_error(libc::EINVAL).to_string()
            );
        }
        other => panic!("unexpected import error: {other:?}"),
    }
    Fixture::closed(peer);
    fixture.unchanged();
}
