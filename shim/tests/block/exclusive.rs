use super::super::*;

#[test]
fn cross_page_monitor_requires_only_reachable_source_extension() {
    assert!(matches!(
        Block::scan(
            0x1ffc,
            source(0x1ffc, &[LOAD]),
            A64Features::new(false, false)
        )
        .unwrap(),
        Scan::More { pc: 0x2000 }
    ));
    let block = complete(0x1ffc, &[LOAD, STORE, RET]);
    assert_eq!(block.source().end(), 0x2008);
    assert_eq!(block.instructions().len(), 3);
    assert!(matches!(
        block.instructions()[1].operation,
        Operation::ExclusiveStore { .. }
    ));
}

#[test]
fn direct_branches_skip_literal_data_inside_the_source() {
    // B at +4 targets +20; the three skipped words are invalid instructions.
    let words = [
        LOAD,
        0x1400_0004,
        0xffff_ffff,
        0xffff_ffff,
        0xffff_ffff,
        STORE,
        RET,
    ];
    let block = complete(0x1000, &words);
    assert_eq!(block.source().byte_len(), 16);
    assert_eq!(
        block
            .source()
            .segments()
            .iter()
            .map(|segment| segment.start()..segment.end())
            .collect::<Vec<_>>(),
        [0x1000..0x1008, 0x1014..0x101c]
    );
    assert_eq!(
        block
            .instructions()
            .iter()
            .map(|instruction| instruction.pc)
            .collect::<Vec<_>>(),
        [0x1000, 0x1004, 0x1014, 0x1018]
    );
}

#[test]
fn retry_and_clear_paths_stay_inside_the_native_region() {
    // CBNZ W3,+20; STLXR; CBNZ W4,+0; RET; CLREX; RET.
    let block = complete(
        0x1000,
        &[LOAD, 0x3500_0083, STORE, 0x35ff_ffa4, RET, CLEAR, RET],
    );
    assert_eq!(block.instructions().len(), 7);
    assert_eq!(block.source().byte_len(), 28);
    assert!(matches!(
        block.instructions()[5].operation,
        Operation::ClearExclusive { .. }
    ));
}

#[test]
fn fully_native_cycles_do_not_require_a_static_termination_proof() {
    // An ordinary native infinite loop can be interrupted by the runtime too.
    let block = complete(0x1000, &[LOAD, 0x1400_0000]);
    assert_eq!(block.instructions().len(), 2);
}

#[test]
fn statically_impossible_branch_does_not_require_its_target() {
    // CBNZ WZR to a far target is never taken; no extra source is required.
    let block = complete(0x1000, &[LOAD, 0x3507_ffff, STORE, RET]);
    assert_eq!(block.instructions().len(), 4);
}

#[test]
fn closed_linear_source_does_not_require_ordinary_bytes_past_its_end() {
    for words in [
        vec![LOAD, STORE],
        // LDAXR W3,[X0]; ORR W2,W2,W3; STLXR W4,W2,[X0]; CBNZ W4,-12.
        vec![LOAD, 0x2a03_0042, STORE, 0x35ff_ffa4],
    ] {
        let source = Source::new(Isa::A64, 0x1000, bytes(&words)).unwrap();
        let block = Block::linear(source, A64Features::new(false, false)).unwrap();
        assert_eq!(block.instructions().len(), words.len());
        assert!(block.deferred().is_empty());
    }
}

#[test]
fn fetched_page_padding_after_a_closed_monitor_stops_at_the_hosted_budget() {
    let mut words = vec![NOP; MAX_SOURCE_BYTES / 4 + 1];
    words[..2].copy_from_slice(&[LOAD, STORE]);
    let block = complete(0x1000, &words);
    assert_eq!(block.source().byte_len(), MAX_SOURCE_BYTES);
    assert!(block.deferred().is_empty());
}
