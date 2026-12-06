use super::*;

const SLOT: usize = 0x6000;

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    bytes: &'static [u8],
    width: usize,
    operation: Operation,
}

#[derive(Clone, Copy)]
enum Operation {
    Bswap,
    Load,
    Store,
}

fn cases() -> [Case; 4] {
    [
        Case {
            name: "bswap",
            bytes: &[0x48, 0x0f, 0xcb],
            width: 8,
            operation: Operation::Bswap,
        },
        Case {
            name: "load",
            bytes: &[0x48, 0x0f, 0x38, 0xf0, 0x01],
            width: 8,
            operation: Operation::Load,
        },
        Case {
            name: "store",
            bytes: &[0x48, 0x0f, 0x38, 0xf1, 0x01],
            width: 8,
            operation: Operation::Store,
        },
        Case {
            name: "store-half",
            bytes: &[0x66, 0x0f, 0x38, 0xf1, 0x01],
            width: 2,
            operation: Operation::Store,
        },
    ]
}

fn prepare(fixture: &mut Fixture, case: &Case) -> (Frame, Frame, Vec<u8>, Vec<u8>) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = SLOT as u64;
    before.gpr[3] = DATA;
    before.flags = 0x202;
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut memory = fixture.bytes();
    if matches!(case.operation, Operation::Load) {
        memory[SLOT..SLOT + case.width].copy_from_slice(&reversed(DATA, case.width));
        before.gpr[0] = 0;
    }
    fixture.write_bytes(0, &memory);
    let mut after = before.clone();
    match case.operation {
        Operation::Bswap => {
            write_width(&mut after, 3, reversed_value(DATA, case.width), case.width)
        }
        Operation::Load => write_width(&mut after, 0, DATA, case.width),
        Operation::Store => {}
    }
    after.materialize_flags().unwrap();
    after = finish(after, case.bytes.len());
    let mut after_memory = memory.clone();
    if matches!(case.operation, Operation::Store) {
        after_memory[SLOT..SLOT + case.width].copy_from_slice(&reversed(DATA, case.width));
    }
    (before, after, memory, after_memory)
}

#[test]
fn every_reachable_byteswap_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
        for offset in (0..artifact.code().len()).step_by(4) {
            let (mut before, after, memory, after_memory) = prepare(&mut fixture, &case);
            before.materialize_flags().unwrap();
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
                        &state,
                        if committed { &after } else { &before },
                        "{} offset={offset} committed={committed}",
                        case.name
                    );
                    assert_eq!(
                        &fixture.bytes(),
                        if committed { &after_memory } else { &memory },
                        "{} offset={offset} committed={committed}",
                        case.name
                    );
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 byteswap BRK captured={captured}");
}
