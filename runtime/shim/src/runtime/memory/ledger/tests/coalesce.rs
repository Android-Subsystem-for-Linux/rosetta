use super::*;
use crate::runtime::files::Table;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn restoring_middle_page_permissions_restores_one_mapping() {
    for page in [4096, 16384] {
        let mut ledger = Ledger::new();
        ledger.replace(page, Fixture::entry(4 * page, 0)).unwrap();
        for _ in 0..32 {
            ledger.protect(2 * page..3 * page, 1).unwrap();
            assert_eq!(ledger.iter().count(), 3);
            ledger.protect(2 * page..3 * page, 3).unwrap();
            assert_eq!(Fixture::rows(&ledger), vec![(page, 4 * page, 0, 3, 0x12)]);
        }
    }
}

#[test]
fn protection_and_replacement_merge_all_continuous_resource_fragments() {
    let resource = Fixture::resource();
    for replacement in [false, true] {
        let mut ledger = Ledger::new();
        for index in 0..5 {
            let mut entry = Fixture::entry((index + 1) * 10, 100 + index * 10);
            entry.protection = if index % 2 == 0 { 3 } else { 1 };
            entry.resource = Some(resource.clone());
            ledger.replace(index * 10, entry).unwrap();
        }
        assert_eq!(ledger.iter().count(), 5);
        if replacement {
            let mut entry = Fixture::entry(40, 110);
            entry.resource = Some(resource.clone());
            ledger.replace(10, entry).unwrap();
        } else {
            ledger.protect(10..40, 3).unwrap();
        }
        assert_eq!(Fixture::rows(&ledger), vec![(0, 50, 100, 3, 0x12)]);
        Fixture::same_resource(&ledger, 49, &resource);
        assert_eq!(Arc::strong_count(&resource), 2);
    }
}

#[test]
fn attributes_offsets_and_resource_presence_prevent_merging() {
    let resource = Fixture::resource();
    for difference in 0..4 {
        let mut ledger = Ledger::new();
        let left = Fixture::entry(10, 100);
        let mut right = Fixture::entry(20, 110);
        match difference {
            0 => right.protection = 1,
            1 => right.flags = 0x21,
            2 => right.offset = 0,
            _ => right.resource = Some(resource.clone()),
        }
        ledger.replace(0, left).unwrap();
        ledger.replace(10, right).unwrap();
        assert_eq!(ledger.iter().count(), 2);
        Fixture::invariant(&ledger);
    }
    // 独立匿名映射都从 offset 0 开始，即使地址相邻也不合并。
    let mut ledger = Ledger::new();
    ledger.replace(0, Fixture::entry(10, 0)).unwrap();
    ledger.replace(10, Fixture::entry(20, 0)).unwrap();
    assert_eq!(ledger.iter().count(), 2);
    ledger.protect(0..20, 1).unwrap();
    assert_eq!(ledger.iter().count(), 2);
}

#[test]
fn equal_inode_and_even_shared_fd_do_not_replace_resource_identity() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "shim-ledger-resource-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let write = std::fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let read_only = std::fs::File::open(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let file = Arc::<std::os::fd::OwnedFd>::new(write.into());
    let first = Table::seeded(10, 1, file.clone()).unwrap().get(10).unwrap();
    let shared_fd = Table::seeded(10, 1, file.clone()).unwrap().get(10).unwrap();
    let separate_fd = Table::seeded(10, 1, Arc::new(read_only.into()))
        .unwrap()
        .get(10)
        .unwrap();
    assert!(first.writable());
    assert!(!separate_fd.writable());
    for second in [shared_fd, separate_fd] {
        assert_eq!(first.identity(), second.identity());
        assert!(!Arc::ptr_eq(&first, &second));
        let mut ledger = Ledger::new();
        for (start, resource) in [(0, first.clone()), (10, second)] {
            let mut entry = Fixture::entry(start + 10, 100 + start);
            entry.protection = 1;
            entry.resource = Some(resource);
            ledger.replace(start, entry).unwrap();
        }
        assert_eq!(ledger.iter().count(), 2);
        ledger.protect(0..20, 1).unwrap();
        assert_eq!(ledger.iter().count(), 2);
    }
}

#[test]
fn removing_and_refilling_a_hole_only_merges_when_it_is_filled() {
    let mut ledger = Ledger::new();
    ledger.replace(0, Fixture::entry(50, 100)).unwrap();
    ledger.remove(10..40).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![(0, 10, 100, 3, 0x12), (40, 50, 140, 3, 0x12)]
    );
    ledger.protect(0..50, 3).unwrap();
    assert!(ledger.get(10).is_none());
    assert_eq!(ledger.iter().count(), 2);
    ledger.replace(10, Fixture::entry(40, 110)).unwrap();
    assert_eq!(Fixture::rows(&ledger), vec![(0, 50, 100, 3, 0x12)]);
}
