use super::super::*;

#[test]
fn forward_loop_test_and_backward_body_share_the_supplied_region() {
    // B +16; three data words; SUBS W0,W0,#1; CBNZ W0,-20; RET.
    let words = [
        0x1400_0004,
        0xffff_ffff,
        0xffff_ffff,
        0xffff_ffff,
        0x7100_0400,
        0x35ff_ff60,
        RET,
    ];
    let block = complete(0x1000, &words);
    assert_eq!(
        block
            .instructions()
            .iter()
            .map(|instruction| instruction.pc)
            .collect::<Vec<_>>(),
        [0x1000, 0x1010, 0x1014, 0x1018]
    );
    assert_eq!(block.source().byte_len(), 16);
    assert_eq!(
        block
            .source()
            .segments()
            .iter()
            .map(|segment| segment.start()..segment.end())
            .collect::<Vec<_>>(),
        [0x1000..0x1004, 0x1010..0x101c]
    );
    assert!(block.deferred().is_empty());

    let mut changed_data = words;
    changed_data[1..4].copy_from_slice(&[0, 0xdac1_0230, LOAD]);
    assert_eq!(complete(0x1000, &changed_data).source(), block.source());
}

#[test]
fn direct_conditional_families_find_both_arms_and_keep_one_join() {
    for branch in [
        0x5400_0081, // B.NE +16.
        0x3400_0080, // CBZ W0,+16.
        0x3500_0080, // CBNZ W0,+16.
        0x3638_0080, // TBZ W0,#7,+16.
        0x3738_0080, // TBNZ W0,#7,+16.
    ] {
        // Each arm jumps to +24; +12 is data, not fallthrough code.
        let block = complete(
            0x1000,
            &[
                branch,
                NOP,
                0x1400_0004,
                0xffff_ffff,
                NOP,
                0x1400_0001,
                NOP,
                RET,
            ],
        );
        assert_eq!(
            block
                .instructions()
                .iter()
                .map(|instruction| instruction.pc)
                .collect::<Vec<_>>(),
            [0x1000, 0x1004, 0x1008, 0x1010, 0x1014, 0x1018, 0x101c],
            "{branch:08x}"
        );
        assert_eq!(block.source().byte_len(), 28);
        assert!(block.deferred().is_empty());
    }
}

#[test]
fn constant_conditions_do_not_admit_unreachable_bytes() {
    for branch in [0x5400_006e, 0x5400_006f] {
        // B.AL/B.NV +12.
        let block = complete(0x1000, &[branch, 0xffff_ffff, LOAD, RET]);
        assert_eq!(
            block
                .instructions()
                .iter()
                .map(|instruction| instruction.pc)
                .collect::<Vec<_>>(),
            [0x1000, 0x100c]
        );
        assert!(block.deferred().is_empty());
    }
    // CBNZ WZR,+0x1000 is never taken and does not demand source extension.
    let block = complete(0x1000, &[0x3500_801f, RET]);
    assert_eq!(block.instructions().len(), 2);
    assert!(block.deferred().is_empty());
}

#[test]
fn unreachable_atomic_words_do_not_select_the_exclusive_scan_mode() {
    for branch in [0x5400_006e, 0x5400_006f, 0xb400_007f, 0x3600_007f] {
        let block = complete(0x1000, &[branch, LOAD, STORE, RET]);
        assert_eq!(
            block
                .instructions()
                .iter()
                .map(|instruction| instruction.pc)
                .collect::<Vec<_>>(),
            [0x1000, 0x100c],
            "always-taken branch {branch:08x} must skip the dead LDXR"
        );
        assert_eq!(block.source().byte_len(), 8);
        assert!(block.deferred().is_empty());
    }
}

#[test]
fn already_supplied_segments_can_reach_before_the_actual_entry() {
    let input = Source::from_segments(
        Isa::A64,
        vec![
            (0x1000, bytes(&[RET]).into()),
            (0x1010, bytes(&[0x17ff_fffc]).into()), // B -16.
        ],
    )
    .unwrap();
    let Scan::Complete(block) =
        Block::scan(0x1010, input.clone(), A64Features::new(false, false)).unwrap()
    else {
        panic!("all reachable instructions were supplied");
    };
    assert_eq!(block.entry(), 0x1010);
    assert_eq!(block.source(), &input);
    assert_eq!(
        block
            .instructions()
            .iter()
            .map(|instruction| instruction.pc)
            .collect::<Vec<_>>(),
        [0x1000, 0x1010]
    );
    assert!(block.deferred().is_empty());
}
