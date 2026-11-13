use super::*;
use crate::ir::{
    BitCountKind, BitTestKind, CarryBinaryKind, DoubleShiftKind, MultiplyKind, RotateKind,
    ShiftKind, Width,
};
use std::sync::Barrier;

pub(super) const OLD: u64 = 0x8000_0000_dead_beef;
pub(super) const KINDS: [BitTestKind; 3] = [
    BitTestKind::Set,
    BitTestKind::Reset,
    BitTestKind::Complement,
];

pub(super) fn encoding(kind: BitTestKind, width: usize, memory: bool, locked: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if locked {
        bytes.push(0xf0);
    }
    if width == 2 {
        bytes.push(0x66);
    }
    if width == 8 {
        bytes.push(0x48);
    }
    let opcode = match kind {
        BitTestKind::Test => 0xa3,
        BitTestKind::Set => 0xab,
        BitTestKind::Reset => 0xb3,
        BitTestKind::Complement => 0xbb,
    };
    bytes.extend([0x0f, opcode, if memory { 0x13 } else { 0xd3 }]);
    bytes
}

pub(super) fn deferred() -> [u64; 4] {
    [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ]
}

pub(super) fn evaluate(
    kind: BitTestKind,
    old: u64,
    offset: i64,
    width: usize,
    flags: u64,
) -> (u64, u64) {
    let bits = (width * 8) as i64;
    let shift = offset.rem_euclid(bits) as u32;
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    let selected = (old >> shift) & 1;
    let bit = 1u64 << shift;
    let result = match kind {
        BitTestKind::Test => old,
        BitTestKind::Set => old | bit,
        BitTestKind::Reset => old & !bit,
        BitTestKind::Complement => old ^ bit,
    } & mask;
    (result, (flags & !1) | selected)
}

pub(super) fn immediate_encoding(
    kind: BitTestKind,
    width: usize,
    memory: bool,
    locked: bool,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    if locked {
        bytes.push(0xf0);
    }
    if width == 2 {
        bytes.push(0x66);
    }
    if width == 8 {
        bytes.push(0x48);
    }
    let extension = match kind {
        BitTestKind::Test => 4,
        BitTestKind::Set => 5,
        BitTestKind::Reset => 6,
        BitTestKind::Complement => 7,
    };
    bytes.extend([
        0x0f,
        0xba,
        (extension << 3) | if memory { 3 } else { 0xc3 },
        0xff,
    ]);
    bytes
}

pub(super) fn expected(
    before: &Frame,
    kind: BitTestKind,
    old: u64,
    offset: i64,
    width: usize,
    length: usize,
) -> (Frame, u64) {
    let mut materialized = before.clone();
    materialized.materialize_flags().unwrap();
    let (result, flags) = evaluate(kind, old, offset, width, materialized.flags);
    let mut after = before.clone();
    after.flags = flags;
    after.deferred = [0; 4];
    (finish(after, length), result)
}

pub(super) fn memory_location(slot: usize, offset: i64, width: usize) -> (usize, i64) {
    let bits = (width * 8) as i64;
    let unit = offset.div_euclid(bits);
    (
        (slot as i64 + unit * width as i64) as usize,
        offset.rem_euclid(bits),
    )
}

#[test]
fn register_forms_mask_offsets_and_replace_only_cf() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, false, false);
            let code = fixture.code(PC, &bytes);
            for old in [0, 1, 0x80, OLD, u64::MAX] {
                for offset in [0, 1, 7, 15, 31, 63, 127, -1, -2, -31] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = offset as u64;
                    before.gpr[3] = old;
                    before.deferred = deferred();
                    let mut materialized = before.clone();
                    materialized.materialize_flags().unwrap();
                    let (result, flags) = evaluate(kind, old, offset, width, materialized.flags);
                    let mut after = before.clone();
                    write_width(&mut after, 3, result, width);
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} old={old:#x} offset={offset}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} old={old:#x} offset={offset}"
                    );
                }
            }
        }
    }
}

#[test]
fn consecutive_bit_tests_replace_the_previous_cf_patch() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut bytes = encoding(BitTestKind::Reset, 4, false, false);
    bytes.extend(encoding(BitTestKind::Set, 4, false, false));
    bytes.extend([0x0f, 0x92, 0xc2]);
    let code = fixture.code(PC, &bytes);
    for original_deferred in [false, true] {
        let mut before = fixture.state(PC, STACK);
        before.gpr[2] = 0;
        before.gpr[3] = 1;
        before.flags = 0x242;
        before.deferred = if original_deferred {
            deferred()
        } else {
            [0; 4]
        };
        let mut materialized = before.clone();
        materialized.materialize_flags().unwrap();
        let (first, first_flags) = evaluate(BitTestKind::Reset, 1, 0, 4, materialized.flags);
        let (result, flags) = evaluate(BitTestKind::Set, first, 0, 4, first_flags);
        let mut after = before.clone();
        write_width(&mut after, 3, result, 4);
        write_width(&mut after, 2, flags & 1, 1);
        after.flags = flags;
        after.deferred = [0; 4];
        after = finish(after, bytes.len());
        let mut state = before;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after, "deferred={original_deferred}");
    }
}

#[test]
fn memory_forms_cover_signed_offsets_backends_and_lock() {
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                for locked in [false, true] {
                    let bytes = encoding(kind, width, true, locked);
                    let code = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let mut fixture = Fixture::new(CAPACITY);
                    let code = fixture.publish(code);
                    for slot in (0x6100usize..0x6120).chain([0x7000 - width + 1]) {
                        for offset in [0, 1, 7, 15, 31, 63, -1, -15, -31, -63] {
                            let (address, bit) = memory_location(slot, offset, width);
                            let old = OLD;
                            fixture.write_bytes(address, &old.to_le_bytes()[..width]);
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[2] = offset as u64;
                            before.gpr[3] = slot as u64;
                            before.deferred = deferred();
                            let mut materialized = before.clone();
                            materialized.materialize_flags().unwrap();
                            let (result, flags) =
                                evaluate(kind, old, bit, width, materialized.flags);
                            let mut after = before.clone();
                            after.flags = flags;
                            after.deferred = [0; 4];
                            after = finish(after, bytes.len());
                            let mut expected_memory = fixture.bytes();
                            expected_memory[address..address + width]
                                .copy_from_slice(&result.to_le_bytes()[..width]);
                            let mut state = before;
                            assert_eq!(
                                fixture.execute(&code, &mut state),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "lse={lse} {kind:?} width={width} locked={locked} slot={slot:#x} offset={offset}"
                            );
                            assert_eq!(state, after);
                            assert_eq!(fixture.bytes(), expected_memory);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn immediate_forms_ignore_high_offset_bits_for_memory_address() {
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                for memory in [false, true] {
                    for locked in [false, true] {
                        if locked && !memory {
                            continue;
                        }
                        let bytes = immediate_encoding(kind, width, memory, locked);
                        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                        let mut fixture = Fixture::new(CAPACITY);
                        let code = fixture.publish(artifact);
                        fixture.write_bytes(SLOT as usize + 1, &OLD.to_le_bytes()[..width]);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[2] = 0x5555_5555_5555_5555;
                        before.gpr[3] = if memory { SLOT + 1 } else { OLD };
                        before.deferred = deferred();
                        let (mut after, result) =
                            expected(&before, kind, OLD, 0xff, width, bytes.len());
                        if !memory {
                            write_width(&mut after, 3, result, width);
                        }
                        let mut expected_memory = fixture.bytes();
                        if memory {
                            expected_memory[SLOT as usize + 1..SLOT as usize + 1 + width]
                                .copy_from_slice(&result.to_le_bytes()[..width]);
                        }
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "lse={lse} {kind:?} width={width} memory={memory} locked={locked}"
                        );
                        assert_eq!(state, after);
                        assert_eq!(fixture.bytes(), expected_memory);
                    }
                }
            }
        }
    }
}

#[test]
fn memory_half_offsets_sign_extend_the_low_sixteen_bits() {
    for lse in [false, true] {
        for kind in KINDS {
            let bytes = encoding(kind, 2, true, true);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.publish(artifact);
            let (address, bit) = memory_location(SLOT as usize + 1, -1, 2);
            fixture.write_bytes(address, &OLD.to_le_bytes()[..2]);
            let mut before = fixture.state(PC, STACK);
            before.gpr[2] = 0xffff;
            before.gpr[3] = SLOT + 1;
            before.deferred = deferred();
            let (after, result) = expected(&before, kind, OLD, bit, 2, bytes.len());
            let mut expected_memory = fixture.bytes();
            expected_memory[address..address + 2].copy_from_slice(&result.to_le_bytes()[..2]);
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "lse={lse} {kind:?}"
            );
            assert_eq!(state, after);
            assert_eq!(fixture.bytes(), expected_memory);
        }
    }
}

#[test]
fn every_reachable_bit_test_word_commits_once_with_only_cf_changed() {
    let mut captured = 0;
    for lse in [false, true] {
        for kind in KINDS {
            for memory in [false, true] {
                for unaligned in [false, true] {
                    if unaligned && !memory {
                        continue;
                    }
                    let bytes = encoding(kind, 4, memory, memory);
                    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let mut fixture = Fixture::new(CAPACITY);
                    let slot = if unaligned { SLOT + 1 } else { SLOT };
                    for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                        if index != 0 && index % 16 == 0 {
                            drop(fixture);
                            fixture = Fixture::new(CAPACITY);
                        }
                        fixture.write_bytes(slot as usize, &OLD.to_le_bytes()[..4]);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[2] = 3;
                        before.gpr[3] = if memory { slot } else { OLD };
                        before.deferred = deferred();
                        let mut materialized = before.clone();
                        materialized.materialize_flags().unwrap();
                        let (result, flags) = evaluate(kind, OLD, 3, 4, materialized.flags);
                        let mut after = before.clone();
                        if !memory {
                            write_width(&mut after, 3, result, 4);
                        }
                        after.flags = flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let original_memory = fixture.bytes();
                        let mut committed_memory = original_memory.clone();
                        if memory {
                            committed_memory[slot as usize..slot as usize + 4]
                                .copy_from_slice(&result.to_le_bytes()[..4]);
                        }
                        let code = fixture.publish(artifact.with_trap(offset));
                        let mut state = before.clone();
                        match fixture.execute(&code, &mut state) {
                            Stop::Fault(fault) => {
                                assert_eq!(fault.signal(), libc::SIGTRAP);
                                let committed = state.pc == after.pc;
                                assert_eq!(
                                    architectural(state.clone()),
                                    architectural(
                                        (if committed { &after } else { &before }).clone()
                                    ),
                                    "lse={lse} {kind:?} memory={memory} unaligned={unaligned} offset={offset}"
                                );
                                assert_eq!(
                                    &fixture.bytes(),
                                    if committed {
                                        &committed_memory
                                    } else {
                                        &original_memory
                                    },
                                    "lse={lse} {kind:?} memory={memory} unaligned={unaligned} offset={offset}"
                                );
                                captured += 1;
                            }
                            Stop::Boundary(ExitKind::Fallthrough) => {}
                            other => panic!("unexpected bit test stop: {other:?}"),
                        }
                    }
                }
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 bit test BRK captured={captured}");
}

#[test]
fn real_threads_do_not_lose_set_or_reset_updates() {
    const THREADS: u64 = 4;
    for lse in [false, true] {
        for kind in [BitTestKind::Set, BitTestKind::Reset] {
            for slot in [SLOT, SLOT + 1] {
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.publish(Fixture::artifact(
                    PC,
                    &encoding(kind, 8, true, true),
                    Fixture::x64_target(lse),
                ));
                fixture.write(
                    slot,
                    if kind == BitTestKind::Set {
                        0
                    } else {
                        u64::MAX
                    },
                );
                let base = fixture.memory.base();
                let barrier = Barrier::new(THREADS as usize);
                std::thread::scope(|scope| {
                    for thread in 0..THREADS {
                        let code = &code;
                        let barrier = &barrier;
                        scope.spawn(move || {
                            let mut execution = ExecutionThread::new().unwrap();
                            barrier.wait();
                            for bit in thread * 16..thread * 16 + 16 {
                                let mut state = frame(Isa::X64);
                                state.pc = PC;
                                state.gpr[2] = bit;
                                state.gpr[3] = slot;
                                state.gpr[4] = STACK;
                                state.flags = 0x202;
                                state.window_base = base;
                                assert_eq!(
                                    unsafe { execution.run(code, &mut state, base) }.unwrap(),
                                    Stop::Boundary(ExitKind::Fallthrough)
                                );
                            }
                        });
                    }
                });
                let expected = if kind == BitTestKind::Set {
                    u64::MAX
                } else {
                    0
                };
                assert_eq!(
                    fixture.read(slot),
                    expected,
                    "lse={lse} {kind:?} slot={slot:#x}"
                );
                eprintln!("x64 bit test concurrency lse={lse} {kind:?} slot={slot:#x}");
            }
        }
    }
}

pub(super) fn condition(flags: u64, condition: u8) -> bool {
    let bit = |index| flags & (1u64 << index) != 0u64;
    match condition {
        0 => bit(11),
        1 => !bit(11),
        2 => bit(0),
        3 => !bit(0),
        4 => bit(6),
        5 => !bit(6),
        6 => bit(0) || bit(6),
        7 => !bit(0) && !bit(6),
        8 => bit(7),
        9 => !bit(7),
        10 => bit(2),
        11 => !bit(2),
        12 => bit(7) != bit(11),
        13 => bit(7) == bit(11),
        14 => bit(6) || bit(7) != bit(11),
        15 => !bit(6) && bit(7) == bit(11),
        _ => unreachable!(),
    }
}

#[test]
fn every_condition_replaces_cf_for_each_deferred_family() {
    let records = [
        deferred(),
        [0x80, 1, 0, ShiftKind::Left.flag_tag(Width::Byte)],
        [1, 0, 0, MultiplyKind::Unsigned.flag_tag(Width::Byte)],
        [0, 0, 0, BitCountKind::Popcount.flag_tag(Width::Word)],
        [0x8000_0001, 1, 3, RotateKind::Left.flag_tag(Width::Word)],
        [
            0xffff_ffff,
            0,
            0,
            CarryBinaryKind::Add.flag_tag(Width::Word) | 0x40,
        ],
        [
            0x8000_0001,
            1,
            3,
            DoubleShiftKind::Left.flag_tag(Width::Word),
        ],
        [0, 1, 1, crate::ir::Binary::Add.flag_tag(Width::Word) | 0x60],
    ];
    let mut fixture = Fixture::new(CAPACITY);
    for record in records {
        for condition_code in 0..16 {
            let mut bytes = encoding(BitTestKind::Set, 4, false, false);
            bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
            let code = fixture.code(PC, &bytes);
            for old in [0, 1] {
                let mut before = fixture.state(PC, STACK);
                before.gpr[2] = 0;
                before.gpr[3] = old;
                before.flags = 0xed7;
                before.deferred = record;
                let (mut after, result) =
                    expected(&before, BitTestKind::Set, old, 0, 4, bytes.len());
                write_width(&mut after, 3, result, 4);
                let predicate = condition(after.flags, condition_code);
                write_width(&mut after, 2, u64::from(predicate), 1);
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "tag={:#x} condition={condition_code} old={old:#x}",
                    record[3]
                );
                assert_eq!(
                    state, after,
                    "tag={:#x} condition={condition_code} old={old:#x}",
                    record[3]
                );
            }
        }
    }
}

#[test]
fn every_condition_observes_new_cf_and_original_other_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for condition_code in 0..16 {
            let mut bytes = encoding(kind, 4, false, false);
            bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
            let code = fixture.code(PC, &bytes);
            for old in [0, 1, 0x8000_0000, OLD, u64::MAX] {
                for offset in [0, 3, 31, 63] {
                    for (original_flags, original_deferred) in [
                        (0xed7, true),
                        (0x202, false),
                        (0x242, false),
                        (0xed7, false),
                    ] {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[2] = offset;
                        before.gpr[3] = old;
                        before.flags = original_flags;
                        before.deferred = if original_deferred {
                            deferred()
                        } else {
                            [0; 4]
                        };
                        let mut materialized = before.clone();
                        materialized.materialize_flags().unwrap();
                        let (result, flags) =
                            evaluate(kind, old, offset as i64, 4, materialized.flags);
                        let mut after = before.clone();
                        write_width(&mut after, 3, result, 4);
                        write_width(
                            &mut after,
                            2,
                            u64::from(condition(flags, condition_code)),
                            1,
                        );
                        after.flags = flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} condition={condition_code} old={old:#x} offset={offset}"
                        );
                        assert_eq!(
                            state, after,
                            "{kind:?} condition={condition_code} old={old:#x} offset={offset} flags={original_flags:#x} deferred={original_deferred}"
                        );
                    }
                }
            }
        }
    }
}
