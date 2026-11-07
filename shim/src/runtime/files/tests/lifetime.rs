use super::*;

#[test]
fn replacing_source_and_retiring_old_fd_preserves_a_mapping_reference() {
    let fixture = Fixture::new();
    let (file, mut peer) = Fixture::channel();
    fixture
        .table
        .updated(Update {
            descriptors: vec![(2, 0, 0)],
            upsert: vec![(20, 2)],
            files: vec![file],
            ..Fixture::update(0)
        })
        .unwrap();
    let mapping = fixture.table.get(20).unwrap();
    let weak = Arc::downgrade(&mapping);
    fixture
        .table
        .updated(Update {
            descriptors: vec![(3, 0, 0)],
            upsert: vec![(20, 3)],
            retired: vec![2],
            files: vec![Fixture::content(b"replacement")],
            ..Fixture::update(1)
        })
        .unwrap();
    Fixture::bytes(&fixture.table.get(20).unwrap(), b"replacement");
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(fixture);
    // 表和其他资源全部析构后，最后一个映射引用仍保有 FD。
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(weak.upgrade().is_some());
    drop(mapping);
    assert!(weak.upgrade().is_none());
    Fixture::closed(peer);
}

#[test]
fn equal_inodes_keep_distinct_open_descriptions_and_permissions() {
    let fixture = Fixture::new();
    let (write, read) = Fixture::opened_pair(b"same inode");
    fixture
        .table
        .updated(Update {
            descriptors: vec![(2, 0, 0), (3, 1, 0)],
            upsert: vec![(20, 2), (21, 3)],
            files: vec![read.into(), write.into()],
            ..Fixture::update(0)
        })
        .unwrap();
    let read = fixture.table.get(20).unwrap();
    let write = fixture.table.get(21).unwrap();
    assert_eq!(read.identity(), write.identity());
    assert!(read.readable());
    assert!(!read.writable());
    assert!(write.readable());
    assert!(write.writable());
    assert!(!Arc::ptr_eq(&read, &write));
    assert_ne!(read.file().as_raw_fd(), write.file().as_raw_fd());
    assert_eq!(
        rustix::io::pwrite(read.file(), b"X", 0).unwrap_err(),
        rustix::io::Errno::BADF
    );
    assert_eq!(rustix::io::pwrite(write.file(), b"X", 0).unwrap(), 1);
    Fixture::bytes(&read, b"Xame inode");
}

#[test]
fn concurrent_duplicate_revision_commits_one_whole_batch() {
    let table = Arc::new(Fixture::new().table);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut peers = Vec::new();
    let mut joins = Vec::new();
    for id in [2, 3] {
        let (file, peer) = Fixture::channel();
        peers.push(peer);
        let table = Arc::clone(&table);
        let barrier = Arc::clone(&barrier);
        joins.push(std::thread::spawn(move || {
            barrier.wait();
            table.updated(Update {
                descriptors: vec![(id, 0, 0)],
                upsert: vec![(20, id)],
                files: vec![file],
                ..Fixture::update(0)
            })
        }));
    }
    barrier.wait();
    for join in joins {
        assert_eq!(join.join().unwrap().unwrap(), 1);
    }
    let mapping = table.get(20).unwrap();
    let mut open = 0;
    let mut closed = 0;
    for peer in &mut peers {
        match peer.read(&mut [0]) {
            Ok(0) => closed += 1,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => open += 1,
            other => panic!("unexpected socket result: {other:?}"),
        }
    }
    assert_eq!((open, closed), (1, 1));
    drop(table);
    drop(mapping);
    for peer in peers {
        Fixture::closed(peer);
    }
}
