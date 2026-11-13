use super::*;

pub(super) const SLOT: usize = 0x7000;

#[derive(Clone, Copy)]
pub(super) struct Case {
    pub kind: BitCountKind,
    pub width: usize,
    pub memory: bool,
    pub source: u64,
}

pub(super) fn cases() -> [Case; 7] {
    [
        Case {
            kind: BitCountKind::Popcount,
            width: 8,
            memory: false,
            source: 0xdead_beef,
        },
        Case {
            kind: BitCountKind::LeadingZero,
            width: 8,
            memory: false,
            source: 0x8000,
        },
        Case {
            kind: BitCountKind::TrailingZero,
            width: 8,
            memory: false,
            source: 0x8000,
        },
        Case {
            kind: BitCountKind::ScanForward,
            width: 8,
            memory: false,
            source: 0x8000,
        },
        Case {
            kind: BitCountKind::ScanBackward,
            width: 8,
            memory: false,
            source: 0x8000,
        },
        Case {
            kind: BitCountKind::ScanForward,
            width: 4,
            memory: false,
            source: 0,
        },
        Case {
            kind: BitCountKind::Popcount,
            width: 8,
            memory: true,
            source: 0xdead_beef,
        },
    ]
}

pub(super) fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>) {
    prepare_source(fixture, case, case.source)
}

pub(super) fn prepare_source(
    fixture: &mut Fixture,
    case: &Case,
    source: u64,
) -> (Frame, Frame, Vec<u8>) {
    let bytes = encoding(case.kind, case.width, case.memory);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = if case.memory { DATA } else { source };
    before.flags = 0x202;
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut memory = fixture.bytes();
    if case.memory {
        memory[SLOT..SLOT + case.width].copy_from_slice(&source.to_le_bytes()[..case.width]);
    }
    fixture.write_bytes(0, &memory);
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let (result, flags, write) = bit_count(case.kind, case.width, source, old.flags);
    let mut after = before.clone();
    if write {
        write_width(&mut after, 0, result, case.width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    after = finish(after, bytes.len());
    (before, after, memory)
}

pub(super) fn check(
    fixture: &Fixture,
    before: &Frame,
    after: &Frame,
    memory: &[u8],
    state: &Frame,
    details: &str,
) -> bool {
    let committed = state.pc == after.pc;
    let mut expected = if committed { after } else { before }.clone();
    assert!(state.exit == expected.exit || state.exit == ExitKind::Fallthrough.encode(0));
    expected.exit = state.exit;
    assert_eq!(
        architectural(state.clone()),
        architectural(expected.clone()),
        "{details}"
    );
    assert_eq!(&fixture.bytes(), memory, "{details}");
    committed
}

#[test]
fn every_reachable_bit_count_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let bytes = encoding(case.kind, case.width, case.memory);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        for offset in (0..artifact.code().len()).step_by(4) {
            let (before, after, memory) = prepare(&mut fixture, &case);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{:?} offset={offset}",
                        case.kind
                    );
                    check(
                        &fixture,
                        &before,
                        &after,
                        &memory,
                        &state,
                        &format!("{:?} offset={offset}", case.kind),
                    );
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{:?} offset={offset}: {other:?}", case.kind),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 bit count BRK captured={captured}");
}
