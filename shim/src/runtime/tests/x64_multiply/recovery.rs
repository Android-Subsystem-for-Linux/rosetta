use super::*;

pub(super) const SLOT: usize = 0x4000;
const SOURCE: u64 = 0xdead_beef;
const RIGHT: u64 = 0x8000_0000_0000_0001;

#[derive(Clone, Copy)]
pub(super) struct Case {
    pub name: &'static str,
    pub bytes: &'static [u8],
    pub kind: MultiplyKind,
    pub width: usize,
    pub implicit: bool,
    pub memory: bool,
    pub immediate: Option<i8>,
}

pub(super) fn cases() -> [Case; 6] {
    [
        Case {
            name: "implicit-double",
            bytes: &[0x48, 0xf7, 0xe3],
            kind: MultiplyKind::Unsigned,
            width: 8,
            implicit: true,
            memory: false,
            immediate: None,
        },
        Case {
            name: "implicit-byte-signed",
            bytes: &[0xf6, 0xeb],
            kind: MultiplyKind::Signed,
            width: 1,
            implicit: true,
            memory: false,
            immediate: None,
        },
        Case {
            name: "explicit-two",
            bytes: &[0x0f, 0xaf, 0xc3],
            kind: MultiplyKind::Signed,
            width: 4,
            implicit: false,
            memory: false,
            immediate: None,
        },
        Case {
            name: "explicit-three",
            bytes: &[0x66, 0x6b, 0xc3, 0xfe],
            kind: MultiplyKind::Signed,
            width: 2,
            implicit: false,
            memory: false,
            immediate: Some(-2),
        },
        Case {
            name: "implicit-memory",
            bytes: &[0x48, 0xf7, 0x21],
            kind: MultiplyKind::Unsigned,
            width: 8,
            implicit: true,
            memory: true,
            immediate: None,
        },
        Case {
            name: "explicit-memory",
            bytes: &[0x0f, 0xaf, 0x01],
            kind: MultiplyKind::Signed,
            width: 4,
            implicit: false,
            memory: true,
            immediate: None,
        },
    ]
}

pub(super) fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>) {
    prepare_source(fixture, case, DATA)
}

pub(super) fn prepare_source(
    fixture: &mut Fixture,
    case: &Case,
    source: u64,
) -> (Frame, Frame, Vec<u8>) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = if case.implicit { RIGHT } else { DATA };
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = SOURCE;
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
    let (left, right) = if case.implicit {
        (if case.memory { source } else { SOURCE }, RIGHT)
    } else if let Some(immediate) = case.immediate {
        (
            if case.memory { source } else { SOURCE },
            immediate as i64 as u64,
        )
    } else {
        (DATA, if case.memory { source } else { SOURCE })
    };
    let product = multiply(case.kind, case.width, left, right, before.flags);
    let mut after = before.clone();
    if case.implicit {
        apply_product(&mut after, &product, case.width);
    } else {
        write_width(&mut after, 0, product.low, case.width);
        after.flags = product.flags;
        after.deferred = [0; 4];
    }
    after = finish(after, case.bytes.len());
    (before, after, memory)
}

#[test]
fn every_reachable_multiply_word_restores_all_destinations_and_old_flags() {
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
                    assert_eq!(fixture.bytes(), memory, "{} offset={offset}", case.name);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 multiply BRK captured={captured}");
}
