use super::*;

pub(super) const SLOT: usize = 0x7000;

#[derive(Clone, Copy)]
pub(super) struct Case {
    pub name: &'static str,
    pub kind: BitPermuteKind,
    pub source: u64,
    pub mask: u64,
}

pub(super) fn cases() -> [Case; 2] {
    [
        Case {
            name: "pdep-memory",
            kind: BitPermuteKind::Deposit,
            source: 0xdead_beef,
            mask: 0xaa55,
        },
        Case {
            name: "pext-memory",
            kind: BitPermuteKind::Extract,
            source: 0xdead_beef,
            mask: 0xaa55,
        },
    ]
}

pub(super) fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>) {
    prepare_mask(fixture, case, case.mask)
}

pub(super) fn prepare_mask(
    fixture: &mut Fixture,
    case: &Case,
    mask: u64,
) -> (Frame, Frame, Vec<u8>) {
    let bytes = encoding(case.kind, 8, true);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = case.source;
    before.gpr[3] = SLOT as u64;
    before.flags = 0x202;
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut memory = fixture.bytes();
    memory[SLOT..SLOT + 8].copy_from_slice(&mask.to_le_bytes());
    fixture.write_bytes(0, &memory);
    let result = permute(case.kind, 8, case.source, mask);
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
fn every_reachable_permute_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let bytes = encoding(case.kind, 8, true);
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
    eprintln!("x64 bit permute BRK captured={captured}");
}
