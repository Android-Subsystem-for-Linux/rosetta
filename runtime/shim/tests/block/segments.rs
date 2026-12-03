use super::super::*;

#[test]
fn a_closed_monitor_uses_readable_code_on_both_sides_of_a_hole() {
    let input = Source::from_segments(
        Isa::A64,
        vec![
            (0x1000, bytes(&[LOAD, 0x1400_07ff]).into()), // B at +4 -> 0x3000.
            (0x3000, bytes(&[STORE, RET]).into()),
        ],
    )
    .unwrap();
    let Scan::Complete(block) =
        Block::scan(0x1000, input.clone(), A64Features::new(false, false)).unwrap()
    else {
        panic!("both actual code fragments are present");
    };
    assert_eq!(block.source(), &input);
    assert_eq!(block.source().byte_len(), 16);
    assert!(block.source().bytes_at(0x2000).is_none());
    assert!(block.deferred().is_empty());
    assert_eq!(
        block
            .instructions()
            .iter()
            .map(|instruction| instruction.pc)
            .collect::<Vec<_>>(),
        [0x1000, 0x1004, 0x3000, 0x3004]
    );
}

#[test]
fn skipped_mutable_data_never_becomes_a_compiler_source_dependency() {
    let words = [
        LOAD,
        0x1400_0004,
        0x1111_1111,
        0x2222_2222,
        0x3333_3333,
        STORE,
        RET,
    ];
    let original = complete(0x1000, &words);
    let mut changed = words;
    changed[2..5].fill(0xffff_ffff);
    let changed = complete(0x1000, &changed);
    assert_eq!(original.source(), changed.source());
    assert_eq!(original.instructions(), changed.instructions());
    assert_eq!(original.source().byte_len(), 16);
    assert!(original.source().bytes_at(0x1008).is_none());
}

#[test]
fn an_available_fragment_is_not_deferred_with_another_edge_still_missing() {
    // Unknown CBNZ from 0x1004 to 0x2000, ordinary B from 0x1008 to 0x3000.
    let input = Source::from_segments(
        Isa::A64,
        vec![
            (0x1000, bytes(&[LOAD, 0x3500_7fe3, 0x1400_07fe]).into()),
            (0x3000, bytes(&[STORE, RET]).into()),
        ],
    )
    .unwrap();
    let block = Block::partial(0x1000, input.clone(), A64Features::new(false, false)).unwrap();
    assert_eq!(block.source(), &input);
    assert_eq!(block.deferred(), [0x2000]);
    assert!(
        block
            .instructions()
            .iter()
            .any(|instruction| instruction.pc == 0x3000)
    );
}
