use super::*;

#[test]
fn replacement_across_entries_and_holes_keeps_outer_offsets() {
    let original = Fixture::resource();
    let replacement = Fixture::resource();
    let mut ledger = Ledger::new();
    for (start, end, offset) in [(10, 30, 70), (40, 60, 140), (80, 100, 280)] {
        let mut entry = Fixture::entry(end, offset);
        entry.resource = Some(original.clone());
        ledger.replace(start, entry).unwrap();
    }
    let mut entry = Fixture::entry(90, 1000);
    entry.resource = Some(replacement.clone());
    entry.flags = 0x21;
    ledger.replace(20, entry).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![
            (10, 20, 70, 3, 0x12),
            (20, 90, 1000, 3, 0x21),
            (90, 100, 290, 3, 0x12),
        ]
    );
    Fixture::same_resource(&ledger, 10, &original);
    Fixture::same_resource(&ledger, 20, &replacement);
    Fixture::same_resource(&ledger, 99, &original);
    assert_eq!(Arc::strong_count(&original), 3);
    assert_eq!(Arc::strong_count(&replacement), 2);
    Fixture::invariant(&ledger);
}

#[test]
fn removal_splits_resources_and_leaves_holes_unmapped() {
    let resource = Fixture::resource();
    let mut ledger = Ledger::new();
    let mut entry = Fixture::entry(100, 200);
    entry.resource = Some(resource.clone());
    ledger.replace(10, entry).unwrap();
    ledger.remove(30..70).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![(10, 30, 200, 3, 0x12), (70, 100, 260, 3, 0x12)]
    );
    Fixture::same_resource(&ledger, 10, &resource);
    Fixture::same_resource(&ledger, 99, &resource);
    assert!(ledger.get(30).is_none());
    assert!(ledger.get(69).is_none());
    ledger.remove(20..80).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![(10, 20, 200, 3, 0x12), (80, 100, 270, 3, 0x12)]
    );
    ledger.remove(0..u64::MAX).unwrap();
    assert!(ledger.iter().next().is_none());
    assert_eq!(Arc::strong_count(&resource), 1);
}

#[test]
fn protection_splits_every_overlap_without_filling_holes() {
    let resource = Fixture::resource();
    let mut ledger = Ledger::new();
    for (start, end, offset) in [(10, 30, 70), (40, 60, 140), (80, 100, 280)] {
        let mut entry = Fixture::entry(end, offset);
        entry.resource = Some(resource.clone());
        ledger.replace(start, entry).unwrap();
    }
    ledger.protect(20..90, 5).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![
            (10, 20, 70, 3, 0x12),
            (20, 30, 80, 5, 0x12),
            (40, 60, 140, 5, 0x12),
            (80, 90, 280, 5, 0x12),
            (90, 100, 290, 3, 0x12),
        ]
    );
    for address in [10, 20, 40, 80, 99] {
        Fixture::same_resource(&ledger, address, &resource);
    }
    for address in [0, 30, 39, 60, 79, 100] {
        assert!(ledger.get(address).is_none());
    }
    assert_eq!(Arc::strong_count(&resource), 6);
    Fixture::invariant(&ledger);
}

#[test]
fn page_geometry_does_not_change_interval_semantics() {
    for page in [4096, 16384] {
        let mut ledger = Ledger::new();
        ledger
            .replace(page, Fixture::entry(9 * page, 20 * page))
            .unwrap();
        ledger.protect(3 * page..7 * page, 1).unwrap();
        ledger.remove(4 * page..6 * page).unwrap();
        ledger
            .replace(5 * page, Fixture::entry(8 * page, 40 * page))
            .unwrap();
        assert_eq!(
            Fixture::rows(&ledger),
            vec![
                (page, 3 * page, 20 * page, 3, 0x12),
                (3 * page, 4 * page, 22 * page, 1, 0x12),
                (5 * page, 8 * page, 40 * page, 3, 0x12),
                (8 * page, 9 * page, 27 * page, 3, 0x12),
            ]
        );
        Fixture::invariant(&ledger);
    }
}

#[test]
fn executable_overlap_tracks_guest_exec_through_protect_and_unmap() {
    let mut ledger = Ledger::new();
    ledger.replace(10, Fixture::entry(20, 100)).unwrap();
    let mut code = Fixture::entry(40, 200);
    code.protection = libc::PROT_READ | libc::PROT_EXEC;
    ledger.replace(30, code).unwrap();
    for (range, expected) in [
        (0..30, false),
        (10..20, false),
        (40..50, false),
        (29..31, true),
        (39..41, true),
        (0..50, true),
        (35..35, false),
    ] {
        assert_eq!(
            ledger.executable_overlaps(range.clone()),
            expected,
            "{range:?}"
        );
    }
    ledger.protect(30..35, libc::PROT_READ).unwrap();
    assert!(!ledger.executable_overlaps(30..35));
    assert!(ledger.executable_overlaps(34..36));
    ledger
        .protect(12..14, libc::PROT_READ | libc::PROT_EXEC)
        .unwrap();
    assert!(ledger.executable_overlaps(10..20));
    ledger.remove(10..40).unwrap();
    assert!(!ledger.executable_overlaps(0..50));
    Fixture::invariant(&ledger);
}
