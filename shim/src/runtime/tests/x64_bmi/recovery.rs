use super::*;

pub(super) const SLOT: usize = 0x7000;

#[derive(Clone, Copy)]
pub(super) struct Case {
    pub name: &'static str,
    pub kind: BmiKind,
    pub memory: bool,
    pub first: u64,
    pub source: u64,
}

pub(super) fn cases() -> [Case; 6] {
    [
        Case {
            name: "andn",
            kind: BmiKind::Andn,
            memory: false,
            first: 0xaaaa_5555,
            source: 0xdead_beef,
        },
        Case {
            name: "blsi",
            kind: BmiKind::Blsi,
            memory: false,
            first: 0,
            source: 0xdead_beef,
        },
        Case {
            name: "bls-mask",
            kind: BmiKind::BlsMask,
            memory: false,
            first: 0,
            source: 0xdead_beef,
        },
        Case {
            name: "bls-reset",
            kind: BmiKind::BlsReset,
            memory: false,
            first: 0,
            source: 0xdead_beef,
        },
        Case {
            name: "bls-reset-zero",
            kind: BmiKind::BlsReset,
            memory: false,
            first: 0,
            source: 0,
        },
        Case {
            name: "andn-memory",
            kind: BmiKind::Andn,
            memory: true,
            first: 0xaaaa_5555,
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
    let bytes = encoding(case.kind, 8, case.memory);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[2] = DATA;
    match (case.kind, case.memory) {
        (BmiKind::Andn, true) => {
            before.gpr[1] = case.first;
            before.gpr[3] = SLOT as u64;
        }
        (BmiKind::Andn, false) => {
            before.gpr[1] = case.first;
            before.gpr[3] = source;
        }
        (_, true) => before.gpr[1] = SLOT as u64,
        (_, false) => before.gpr[1] = source,
    }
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
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let (result, flags) = bmi(case.kind, 8, case.first, source, old.flags);
    let mut after = before.clone();
    write_width(&mut after, 0, result, 8);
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
fn every_reachable_bmi_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let bytes = encoding(case.kind, 8, case.memory);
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
    eprintln!("x64 BMI BRK captured={captured}");
}
