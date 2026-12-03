use super::super::*;

#[test]
fn source_scope_and_span_budget_cuts_never_become_ready_deferred_edges() {
    for (entry, instruction) in [
        (0x1000, 0x1400_0400), // B to an unsupplied next page at +0x1000.
        (0x1008, 0x17ff_fffe), // B to an unsupplied earlier address at -8.
    ] {
        let input = source(entry, &[instruction]);
        let Scan::Complete(block) =
            Block::scan(entry, input.clone(), A64Features::new(false, false)).unwrap()
        else {
            panic!("ordinary scope cuts cannot ask for new pages");
        };
        assert_eq!(block.source(), &input);
        assert!(block.deferred().is_empty());
        assert!(
            Block::partial(entry, input, A64Features::new(false, false))
                .unwrap()
                .deferred()
                .is_empty()
        );
    }
    // The distant target is present and readable in Source, but exceeds budget.
    let input = Source::from_segments(
        Isa::A64,
        vec![
            (0x1000, bytes(&[0x1400_1001]).into()),
            (0x1000 + MAX_SOURCE_BYTES as u64 + 4, bytes(&[RET]).into()),
        ],
    )
    .unwrap();
    let Scan::Complete(block) =
        Block::scan(0x1000, input.clone(), A64Features::new(false, false)).unwrap()
    else {
        panic!("ordinary budget cuts cannot request another read");
    };
    assert_eq!(block.instructions().len(), 1);
    assert_eq!(block.source().byte_len(), 4);
    assert!(block.deferred().is_empty());
    assert!(
        Block::partial(0x1000, input, A64Features::new(false, false))
            .unwrap()
            .deferred()
            .is_empty()
    );
}

#[test]
fn a_new_atomic_target_starts_its_own_original_exclusive_region() {
    let input = source(
        0x1000,
        &[
            0x1400_0004,
            0xffff_ffff,
            0xffff_ffff,
            0xffff_ffff,
            LOAD,
            STORE,
            RET,
        ],
    );
    let Scan::Complete(ordinary) =
        Block::scan(0x1000, input.clone(), A64Features::new(false, false)).unwrap()
    else {
        panic!("ordinary scanning must stop before the new LDXR");
    };
    assert_eq!(ordinary.instructions().len(), 1);
    assert_eq!(ordinary.source().byte_len(), 4);
    assert!(ordinary.deferred().is_empty());

    let Scan::Complete(exclusive) =
        Block::scan(0x1010, input, A64Features::new(false, false)).unwrap()
    else {
        panic!("the original exclusive region is fully supplied");
    };
    assert_eq!(exclusive.instructions().len(), 3);
    assert!(matches!(
        exclusive.instructions()[0].operation,
        Operation::ExclusiveLoad { .. }
    ));
    assert!(matches!(
        exclusive.instructions()[1].operation,
        Operation::ExclusiveStore { .. }
    ));
    assert_eq!(exclusive.entry(), 0x1010);
    assert!(exclusive.deferred().is_empty());
    assert_eq!(
        complete(0x1000, &[NOP, LOAD, STORE, RET])
            .instructions()
            .len(),
        4
    );
}

#[test]
fn future_bad_instructions_are_typed_only_at_their_true_pc() {
    for (word, kind) in [
        (0xffff_ffff, ExitKind::UndefinedInstruction),
        (0xdac1_0230, ExitKind::UndefinedInstruction),
    ] {
        let block = complete(0x1000, &[0x3400_0080, NOP, RET, 0xffff_ffff, word]);
        let future = block.instructions().last().unwrap();
        assert_eq!(future.pc, 0x1010);
        assert!(matches!(future.operation, Operation::Exit {
            kind: actual, target: shim::ir::Value::Immediate(0x1010), condition: None
        } if actual == kind));
        assert_eq!(block.source().byte_len(), 16);
        assert!(block.deferred().is_empty());
    }
}

#[test]
fn calls_and_indirect_control_stay_cold() {
    for instruction in [0x9400_0001, 0xd61f_0200, RET, 0xd400_0001] {
        let block = complete(0x1000, &[instruction, NOP, RET]);
        assert_eq!(block.instructions().len(), 1, "{instruction:08x}");
        assert_eq!(block.source().byte_len(), 4);
        assert!(block.deferred().is_empty());
    }
}

#[test]
fn instruction_maintenance_and_synchronization_continue_the_region() {
    for maintenance in [0xd50b_7520, 0xd503_3fdf] {
        let block = complete(0x1000, &[maintenance, NOP, RET]);
        assert_eq!(block.instructions().len(), 3, "{maintenance:08x}");
        assert_eq!(block.source().byte_len(), 12);
    }
}
