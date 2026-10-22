//! 协议性质随真实区间编辑保留；字节 oracle 与分段算法独立。
use super::*;

mod model;

#[test]
fn marking_protocol_preserves_sources_offsets_and_splits_until_properties_match() {
    let resource = Fixture::resource();
    let mut ledger = Ledger::new();
    let mut original = Fixture::entry(64, 100);
    original.resource = Some(resource.clone());
    ledger.replace(0, original).unwrap();
    ledger.pin_protocol(16..32).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![
            (0, 16, 100, 3, 0x12),
            (16, 32, 116, 3, 0x12),
            (32, 64, 132, 3, 0x12)
        ]
    );
    assert_eq!(
        ledger
            .iter()
            .map(|(_, entry)| entry.protocol)
            .collect::<Vec<_>>(),
        [false, true, false]
    );
    ledger.pin_protocol(32..48).unwrap();
    assert_eq!(
        Fixture::rows(&ledger),
        vec![
            (0, 16, 100, 3, 0x12),
            (16, 48, 116, 3, 0x12),
            (48, 64, 148, 3, 0x12)
        ]
    );
    ledger.protect(24..40, 1).unwrap();
    assert_eq!(ledger.iter().count(), 5);
    for address in 0..64 {
        let (start, entry) = ledger.get(address).unwrap();
        assert_eq!(entry.offset + address - start, 100 + address);
        assert_eq!(entry.protocol, (16..48).contains(&address));
        assert_eq!(
            entry.protection,
            if (24..40).contains(&address) { 1 } else { 3 }
        );
        Fixture::same_resource(&ledger, address, &resource);
    }
    ledger.protect(24..40, 3).unwrap();
    assert_eq!(ledger.iter().count(), 3);
    ledger.pin_protocol(16..48).unwrap();
    assert_eq!(ledger.iter().count(), 3, "repeat marking is idempotent");
    assert_eq!(Arc::strong_count(&resource), 4);
}

#[test]
fn protocol_overlap_distinguishes_touches_gaps_and_partial_intersections() {
    let mut ledger = Ledger::new();
    ledger.replace(10, Fixture::entry(20, 100)).unwrap();
    ledger.replace(30, Fixture::entry(40, 200)).unwrap();
    ledger.pin_protocol(10..20).unwrap();
    ledger.pin_protocol(30..40).unwrap();
    for (range, expected) in [
        (0..10, false),
        (20..30, false),
        (40..50, false),
        (20..20, false),
        (9..11, true),
        (19..21, true),
        (29..31, true),
        (39..41, true),
        (0..50, true),
    ] {
        assert_eq!(
            ledger.protocol_overlaps(range.clone()),
            expected,
            "{range:?}"
        );
    }
    let reversed = Range { start: 31, end: 29 };
    assert!(!ledger.protocol_overlaps(reversed));
    Fixture::invariant(&ledger);
}
