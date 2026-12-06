use super::*;
use crate::runtime::files::{Table, Update};

#[test]
fn retired_resource_lives_until_its_last_split_is_removed() {
    let (file, mut peer) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    let table = Table::seeded(10, 1, Arc::new(file.into())).unwrap();
    let resource = table.get(10).unwrap();
    let weak = Arc::downgrade(&resource);
    let mut ledger = Ledger::new();
    let mut entry = Fixture::entry(100, 500);
    entry.resource = Some(resource.clone());
    ledger.replace(10, entry).unwrap();
    ledger.protect(30..70, 1).unwrap();
    assert_eq!(Arc::strong_count(&resource), 5);
    table
        .updated(Update {
            base_revision: 0,
            revision: 1,
            descriptors: Vec::new(),
            upsert: Vec::new(),
            removed: vec![10],
            retired: vec![1],
            files: Vec::new(),
        })
        .unwrap();
    assert_eq!(table.resource_count(), 0);
    assert!(table.get(10).is_err());
    for address in [10, 30, 70] {
        Fixture::same_resource(&ledger, address, &resource);
    }
    drop(resource);
    drop(table);
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    ledger.remove(10..70).unwrap();
    assert!(weak.upgrade().is_some());
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    ledger.remove(70..100).unwrap();
    assert!(weak.upgrade().is_none());
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
}
