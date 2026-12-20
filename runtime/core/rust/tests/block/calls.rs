use super::super::*;

#[test]
fn known_self_call_adds_its_real_continuation_once() {
    let block = complete(0x1000, &[0x9400_0000, RET]);
    assert_eq!(block.continuations(), [0x1004]);
    assert_eq!(block.instructions().len(), 2);
    assert_eq!(block.source().byte_len(), 8);
    assert!(block.deferred().is_empty());
}

#[test]
fn independently_reached_calls_have_ordered_unique_continuations() {
    let block = complete(
        0x1000,
        &[
            0x3400_0060, // CBZ W0,second call at +12.
            0x97ff_ffff, // BL entry.
            0xd65f_0260, // RET X19.
            0x97ff_fffd, // BL entry.
            0xd65f_0280, // RET X20.
        ],
    );
    assert_eq!(block.continuations(), [0x1008, 0x1010]);
    assert_eq!(block.instructions().len(), 5);
    assert_eq!(block.source().byte_len(), 20);
}

#[test]
fn unknown_callee_missing_continuation_and_exclusive_calls_stay_cold() {
    let unknown = complete(0x1000, &[0x9400_0002, NOP, RET]);
    assert_eq!(unknown.instructions().len(), 1);
    assert!(unknown.continuations().is_empty());
    let missing = complete(0x1000, &[0x9400_0000]);
    assert_eq!(missing.instructions().len(), 1);
    assert!(missing.continuations().is_empty());
    let exclusive = complete(0x1000, &[LOAD, CLEAR, 0x97ff_fffe, RET]);
    assert_eq!(exclusive.instructions().len(), 3);
    assert!(exclusive.continuations().is_empty());
}

#[test]
fn explicit_linear_input_does_not_claim_the_scanners_call_policy() {
    let input = source(0x1000, &[0x9400_0000, RET]);
    let block = Block::linear(input.clone(), A64Features::new(false, false)).unwrap();
    assert_eq!(block.source(), &input);
    assert_eq!(block.instructions().len(), 2);
    assert!(block.continuations().is_empty());
}

#[test]
fn a_new_atomic_continuation_does_not_turn_the_caller_into_an_exclusive_region() {
    let block = complete(0x1000, &[0x9400_0000, LOAD, STORE, RET]);
    assert_eq!(block.instructions().len(), 1);
    assert_eq!(block.source().byte_len(), 4);
    assert!(block.continuations().is_empty());
}
