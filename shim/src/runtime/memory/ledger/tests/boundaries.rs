use super::*;

#[test]
fn lookup_and_overlap_use_half_open_boundaries() {
    let mut ledger = Ledger::new();
    for (start, end) in [(40, 50), (10, 20), (20, 30), (u64::MAX - 2, u64::MAX)] {
        ledger.replace(start, Fixture::entry(end, 0)).unwrap();
    }
    for (address, start) in [
        (0, None),
        (9, None),
        (10, Some(10)),
        (19, Some(10)),
        (20, Some(20)),
        (29, Some(20)),
        (30, None),
        (39, None),
        (40, Some(40)),
        (49, Some(40)),
        (50, None),
        (u64::MAX - 1, Some(u64::MAX - 2)),
        (u64::MAX, None),
    ] {
        assert_eq!(ledger.get(address).map(|(start, _)| start), start);
    }
    for (range, expected) in [
        (0..10, vec![]),
        (10..10, vec![]),
        (20..20, vec![]),
        (Range { start: 20, end: 10 }, vec![]),
        (19..21, vec![10, 20]),
        (30..40, vec![]),
        (29..41, vec![20, 40]),
    ] {
        assert_eq!(
            ledger
                .overlapping(range)
                .into_iter()
                .map(|(start, _)| start)
                .collect::<Vec<_>>(),
            expected
        );
    }
    Fixture::invariant(&ledger);
}

#[test]
fn invalid_edits_preserve_rows_and_resource_references() {
    let resource = Fixture::resource();
    let mut ledger = Ledger::new();
    let mut entry = Fixture::entry(200, u64::MAX - 100);
    entry.resource = Some(resource.clone());
    ledger.replace(100, entry).unwrap();
    let before = Fixture::rows(&ledger);
    for (start, entry, expected) in [
        (120, Fixture::entry(120, 0), LedgerError::InvalidRange),
        (121, Fixture::entry(120, 0), LedgerError::InvalidRange),
        (
            120,
            Fixture::entry(121, u64::MAX),
            LedgerError::OffsetOverflow,
        ),
        (0, Fixture::entry(u64::MAX, 1), LedgerError::OffsetOverflow),
    ] {
        assert_eq!(ledger.replace(start, entry), Err(expected));
        assert_eq!(Fixture::rows(&ledger), before);
        Fixture::same_resource(&ledger, 150, &resource);
        assert_eq!(Arc::strong_count(&resource), 2);
    }
    assert_eq!(
        ledger.remove(Range {
            start: 151,
            end: 150,
        }),
        Err(LedgerError::InvalidRange)
    );
    assert_eq!(
        ledger.protect(
            Range {
                start: 151,
                end: 150,
            },
            0,
        ),
        Err(LedgerError::InvalidRange)
    );
    for address in [0, 100, 150, 200, u64::MAX] {
        ledger.remove(address..address).unwrap();
        ledger.protect(address..address, 0).unwrap();
    }
    assert_eq!(Fixture::rows(&ledger), before);
    assert_eq!(Arc::strong_count(&resource), 2);
    ledger.protect(125..175, 1).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![
            (100, 125, u64::MAX - 100, 3, 0x12),
            (125, 175, u64::MAX - 75, 1, 0x12),
            (175, 200, u64::MAX - 25, 3, 0x12),
        ]
    );
    Fixture::invariant(&ledger);
}
