use super::*;

pub(super) const SLOT: usize = 0x5000;

#[derive(Clone, Copy)]
pub(super) struct Case {
    pub name: &'static str,
    pub bytes: &'static [u8],
    pub kind: DivideKind,
    pub width: usize,
    pub memory: bool,
    pub low: u64,
    pub high: u64,
    pub divisor: u64,
}

pub(super) fn cases() -> [Case; 5] {
    [
        Case {
            name: "unsigned-long",
            bytes: &[0x48, 0xf7, 0xf3],
            kind: DivideKind::Unsigned,
            width: 8,
            memory: false,
            low: 10,
            high: 1,
            divisor: 3,
        },
        Case {
            name: "signed-long",
            bytes: &[0x48, 0xf7, 0xfb],
            kind: DivideKind::Signed,
            width: 8,
            memory: false,
            low: 10,
            high: 1,
            divisor: 3,
        },
        Case {
            name: "signed-byte",
            bytes: &[0xf6, 0xfb],
            kind: DivideKind::Signed,
            width: 1,
            memory: false,
            low: 10,
            high: 0,
            divisor: 3,
        },
        Case {
            name: "unsigned-word",
            bytes: &[0xf7, 0xf3],
            kind: DivideKind::Unsigned,
            width: 4,
            memory: false,
            low: 10,
            high: 0,
            divisor: 3,
        },
        Case {
            name: "unsigned-memory-long",
            bytes: &[0x48, 0xf7, 0x31],
            kind: DivideKind::Unsigned,
            width: 8,
            memory: true,
            low: 10,
            high: 1,
            divisor: 3,
        },
    ]
}

pub(super) fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>) {
    prepare_source(fixture, case, case.divisor)
}

pub(super) fn prepare_source(
    fixture: &mut Fixture,
    case: &Case,
    source: u64,
) -> (Frame, Frame, Vec<u8>) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = case.low;
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = case.high;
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
    let result = divide(case.kind, case.width, case.low, case.high, source).unwrap();
    let mut after = before.clone();
    apply_division(&mut after, &result, case.width);
    after.materialize_flags().unwrap();
    after = finish(after, case.bytes.len());
    (before, after, memory)
}

#[test]
fn every_reachable_division_word_restores_old_or_new_complete_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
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
                    let committed = state.pc == after.pc;
                    assert_eq!(
                        architectural(state.clone()),
                        architectural((if committed { &after } else { &before }).clone()),
                        "{} offset={offset} committed={committed}",
                        case.name
                    );
                    assert_eq!(fixture.bytes(), memory);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 division BRK captured={captured}");
}

#[test]
fn late_divide_errors_preserve_destinations_and_only_materialize_old_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DivideKind::Unsigned, DivideKind::Signed] {
        let bytes = if kind == DivideKind::Unsigned {
            &[0x48, 0xf7, 0xf3][..]
        } else {
            &[0x48, 0xf7, 0xfb][..]
        };
        let code = fixture.code(PC, bytes);
        let mut before = fixture.state(PC, STACK);
        before.gpr[0] = 10;
        before.gpr[2] = 1;
        before.gpr[3] = 1;
        before.flags = 0x202;
        before.deferred = [
            0,
            1,
            u64::from(u32::MAX),
            crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
        ];
        let mut state = before.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
            panic!("{kind:?} did not raise #DE")
        };
        assert_eq!(fault.signal(), libc::SIGFPE);
        assert_eq!(fault.code(), linux_raw_sys::general::FPE_INTDIV as i32);
        assert_eq!(fault.address(), PC);
        let mut after = before;
        after.materialize_flags().unwrap();
        after.exit = ExitKind::X64DivideError.encode(bytes.len() as u8);
        assert_eq!(state, after, "{kind:?}");
    }
}
