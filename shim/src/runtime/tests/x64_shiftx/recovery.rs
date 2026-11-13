use super::*;

pub(super) const SLOT: usize = 0x7000;

#[derive(Clone, Copy)]
pub(super) struct Case {
    pub name: &'static str,
    pub kind: ShiftXKind,
    pub memory: bool,
    pub count: u8,
    pub source: u64,
}

pub(super) fn cases() -> [Case; 5] {
    [
        Case {
            name: "shlx",
            kind: ShiftXKind::Left,
            memory: false,
            count: 7,
            source: 0xdead_beef,
        },
        Case {
            name: "shrx",
            kind: ShiftXKind::Right,
            memory: false,
            count: 7,
            source: 0xdead_beef,
        },
        Case {
            name: "sarx",
            kind: ShiftXKind::Arithmetic,
            memory: false,
            count: 7,
            source: 0xdead_beef,
        },
        Case {
            name: "rorx",
            kind: ShiftXKind::RotateRight,
            memory: false,
            count: 7,
            source: 0xdead_beef,
        },
        Case {
            name: "rorx-memory",
            kind: ShiftXKind::RotateRight,
            memory: true,
            count: 7,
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
    let bytes = encoding(case.kind, 8, case.memory, case.count);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = if case.memory { SLOT as u64 } else { source };
    before.gpr[2] = case.count as u64;
    before.flags = 0x202;
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut memory = fixture.bytes();
    if case.memory {
        memory[SLOT..SLOT + 8].copy_from_slice(&source.to_le_bytes());
    }
    fixture.write_bytes(0, &memory);
    let result = shiftx(case.kind, 8, source, u64::from(case.count));
    let mut after = before.clone();
    write_width(&mut after, 0, result, 8);
    after.materialize_flags().unwrap();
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
fn every_reachable_shiftx_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let bytes = encoding(case.kind, 8, case.memory, case.count);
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
                        "{} offset={offset}",
                        case.name
                    );
                    check(
                        &fixture,
                        &before,
                        &after,
                        &memory,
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
    eprintln!("x64 BMI2 shift BRK captured={captured}");
}
