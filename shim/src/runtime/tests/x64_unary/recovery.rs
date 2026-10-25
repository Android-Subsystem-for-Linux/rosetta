use super::*;

pub(super) const SLOT: usize = 0x6000;

#[derive(Clone, Copy)]
pub(super) struct Case {
    pub name: &'static str,
    pub kind: UnaryKind,
    pub width: usize,
    pub memory: bool,
}

pub(super) fn cases() -> [Case; 8] {
    [
        Case {
            name: "register-not",
            kind: UnaryKind::Not,
            width: 1,
            memory: false,
        },
        Case {
            name: "register-neg",
            kind: UnaryKind::Neg,
            width: 4,
            memory: false,
        },
        Case {
            name: "register-inc",
            kind: UnaryKind::Inc,
            width: 8,
            memory: false,
        },
        Case {
            name: "register-dec",
            kind: UnaryKind::Dec,
            width: 2,
            memory: false,
        },
        Case {
            name: "memory-not",
            kind: UnaryKind::Not,
            width: 1,
            memory: true,
        },
        Case {
            name: "memory-neg",
            kind: UnaryKind::Neg,
            width: 4,
            memory: true,
        },
        Case {
            name: "memory-inc",
            kind: UnaryKind::Inc,
            width: 8,
            memory: true,
        },
        Case {
            name: "memory-dec",
            kind: UnaryKind::Dec,
            width: 2,
            memory: true,
        },
    ]
}

pub(super) fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>, Vec<u8>) {
    prepare_value(fixture, case, DATA)
}

pub(super) fn prepare_value(
    fixture: &mut Fixture,
    case: &Case,
    value: u64,
) -> (Frame, Frame, Vec<u8>, Vec<u8>) {
    let bytes = encoding(case.kind, case.width, case.memory);
    let mut before = fixture.state(PC, STACK);
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = value;
    before.flags = 0x202;
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut memory = fixture.bytes();
    if case.memory {
        memory[SLOT..SLOT + case.width].copy_from_slice(&value.to_le_bytes()[..case.width]);
    }
    fixture.write_bytes(0, &memory);
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let (result, flags) = unary(case.kind, case.width, value, old.flags);
    let mut after = before.clone();
    if !case.memory {
        write_width(&mut after, 3, result, case.width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    after = finish(after, bytes.len());
    let mut after_memory = memory.clone();
    if case.memory {
        after_memory[SLOT..SLOT + case.width].copy_from_slice(&result.to_le_bytes()[..case.width]);
    }
    (before, after, memory, after_memory)
}

fn check(
    fixture: &Fixture,
    before: &Frame,
    after: &Frame,
    memory: &[u8],
    after_memory: &[u8],
    state: &Frame,
    details: &str,
) -> bool {
    let committed = state.pc == after.pc;
    assert_eq!(state, if committed { after } else { before }, "{details}");
    assert_eq!(
        &fixture.bytes(),
        if committed { after_memory } else { memory },
        "{details}"
    );
    committed
}

#[test]
fn every_reachable_unary_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let bytes = encoding(case.kind, case.width, case.memory);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index != 0 && index % 16 == 0 {
                drop(fixture);
                fixture = Fixture::new(CAPACITY);
            }
            let (before, after, memory, after_memory) = prepare(&mut fixture, &case);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name
                    );
                    check(
                        &fixture,
                        &before,
                        &after,
                        &memory,
                        &after_memory,
                        &state,
                        &format!("{} offset={offset}", case.name),
                    );
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 unary BRK captured={captured}");
}

pub(super) fn check_notification(
    fixture: &Fixture,
    before: &Frame,
    after: &Frame,
    memory: &[u8],
    after_memory: &[u8],
    state: &Frame,
    details: &str,
) -> bool {
    let committed = state.pc == after.pc;
    let mut expected = if committed { after } else { before }.clone();
    assert!(state.exit == expected.exit || state.exit == ExitKind::Fallthrough.encode(0));
    expected.exit = state.exit;
    assert_eq!(state, &expected, "{details}");
    assert_eq!(
        &fixture.bytes(),
        if committed { after_memory } else { memory },
        "{details}"
    );
    committed
}
