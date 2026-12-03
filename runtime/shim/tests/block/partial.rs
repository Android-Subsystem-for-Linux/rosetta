use super::super::*;

#[test]
fn backward_reload_expands_before_the_entry_and_preserves_its_identity() {
    let words = [
        NOP,
        0x3400_00e3,
        LOAD,
        0x35ff_ffa3,
        STORE,
        0x35ff_ffa4,
        RET,
        NOP,
        RET,
    ];
    let initial = source(0x1008, &words[2..]);
    assert!(matches!(
        Block::scan(0x1008, initial, A64Features::new(false, false)).unwrap(),
        Scan::More { pc: 0x1000 }
    ));
    let Scan::Complete(block) = Block::scan(
        0x1008,
        source(0x1000, &words),
        A64Features::new(false, false),
    )
    .unwrap() else {
        panic!("complete actual snapshot still requests source");
    };
    assert_eq!(block.source().start(), 0x1000);
    assert_eq!(block.entry(), 0x1008);
    assert_eq!(block.source().end(), 0x1024);
    assert!(
        block
            .instructions()
            .iter()
            .any(|instruction| instruction.pc == 0x1000)
    );
    assert!(
        !block
            .instructions()
            .iter()
            .any(|instruction| instruction.pc == 0x101c)
    );
}

#[test]
fn missing_conditional_edge_is_deferred_without_rejecting_the_readable_path() {
    // CBNZ W3,+0x2000 is unknown; its target is outside the supplied snapshot.
    let actual = source(0x1000, &[LOAD, 0x3500_7fe3, STORE, RET]);
    let block = Block::partial(0x1000, actual.clone(), A64Features::new(false, false)).unwrap();
    assert_eq!(block.deferred(), [0x2000]);
    assert_eq!(block.source(), &actual);
    assert!(matches!(
        block.instructions()[2].operation,
        Operation::ExclusiveStore { .. }
    ));
}

#[test]
fn a_missing_monitor_continuation_records_its_actual_guest_address() {
    let block = Block::partial(
        0x1ffc,
        source(0x1ffc, &[LOAD]),
        A64Features::new(false, false),
    )
    .unwrap();
    assert_eq!(block.deferred(), [0x2000]);
    assert_eq!(block.source().start(), 0x1ffc);
    assert_eq!(block.entry(), 0x1ffc);
    assert_eq!(block.instructions().len(), 1);
}
