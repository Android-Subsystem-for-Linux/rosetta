use super::*;
use model::{cmpxchg, xadd};

#[derive(Clone, Copy)]
struct Part {
    index: usize,
    shift: u32,
}

const RAX: Part = Part { index: 0, shift: 0 };
const AH: Part = Part { index: 0, shift: 8 };
const RDX: Part = Part { index: 2, shift: 0 };
const RBX: Part = Part { index: 3, shift: 0 };

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    xadd: bool,
    width: usize,
    modrm: u8,
    destination: Part,
    source: Part,
}

fn cases() -> [Case; 11] {
    [
        Case {
            name: "xadd-al-ah",
            xadd: true,
            width: 1,
            modrm: 0xe0,
            destination: RAX,
            source: AH,
        },
        Case {
            name: "xadd-ah-al",
            xadd: true,
            width: 1,
            modrm: 0xc4,
            destination: AH,
            source: RAX,
        },
        Case {
            name: "xadd-ah-ah",
            xadd: true,
            width: 1,
            modrm: 0xe4,
            destination: AH,
            source: AH,
        },
        Case {
            name: "xadd-eax-eax",
            xadd: true,
            width: 4,
            modrm: 0xc0,
            destination: RAX,
            source: RAX,
        },
        Case {
            name: "xadd-eax-edx",
            xadd: true,
            width: 4,
            modrm: 0xd0,
            destination: RAX,
            source: RDX,
        },
        Case {
            name: "cmpxchg-al-ah",
            xadd: false,
            width: 1,
            modrm: 0xe0,
            destination: RAX,
            source: AH,
        },
        Case {
            name: "cmpxchg-ah-al",
            xadd: false,
            width: 1,
            modrm: 0xc4,
            destination: AH,
            source: RAX,
        },
        Case {
            name: "cmpxchg-ah-ah",
            xadd: false,
            width: 1,
            modrm: 0xe4,
            destination: AH,
            source: AH,
        },
        Case {
            name: "cmpxchg-eax-edx",
            xadd: false,
            width: 4,
            modrm: 0xd0,
            destination: RAX,
            source: RDX,
        },
        Case {
            name: "cmpxchg-ebx-eax",
            xadd: false,
            width: 4,
            modrm: 0xc3,
            destination: RBX,
            source: RAX,
        },
        Case {
            name: "cmpxchg-eax-eax",
            xadd: false,
            width: 4,
            modrm: 0xc0,
            destination: RAX,
            source: RAX,
        },
    ]
}

fn read(state: &Frame, part: Part, width: usize) -> u64 {
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    (state.gpr[part.index] >> part.shift) & mask
}

fn write(state: &mut Frame, part: Part, value: u64, width: usize) {
    if part.shift == 0 {
        write_width(state, part.index, value, width);
    } else {
        let mask = 0xffu64 << part.shift;
        state.gpr[part.index] = (state.gpr[part.index] & !mask) | ((value & 0xff) << part.shift);
    }
}

fn bytes(case: &Case) -> Vec<u8> {
    vec![
        0x0f,
        match (case.xadd, case.width == 1) {
            (true, true) => 0xc0,
            (true, false) => 0xc1,
            (false, true) => 0xb0,
            (false, false) => 0xb1,
        },
        case.modrm,
    ]
}

fn expected(case: &Case, before: &Frame) -> Frame {
    let length = bytes(case).len();
    let old = read(before, case.destination, case.width);
    let source = read(before, case.source, case.width);
    let expected = read(before, RAX, case.width);
    let matches = expected == old;
    let (result, flags) = if case.xadd {
        let (result, flags, _) = xadd(old, source, case.width, before.flags);
        (result, flags)
    } else {
        cmpxchg(expected, old, source, case.width, before.flags)
    };
    let mut after = before.clone();
    if case.xadd {
        write(&mut after, case.source, old, case.width);
    } else if !matches {
        write(&mut after, RAX, old, case.width);
    }
    if case.xadd || matches {
        write(&mut after, case.destination, result, case.width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    finish(after, length)
}

fn input(fixture: &Fixture, case: &Case, delta: u64) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = 0x1122_3344_5566_7788u64.wrapping_add(delta);
    before.gpr[2] = 0x8000_0000_dead_beef;
    before.gpr[3] = 0x0102_0304_0506_0708;
    before.flags = 0xed7;
    let _ = case;
    before
}

#[test]
fn high_byte_and_accumulator_aliases_follow_x86_write_order() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in cases() {
        let code = fixture.code(PC, &bytes(&case));
        for delta in [0, 1, 1u64 << 63] {
            let before = input(&fixture, &case, delta);
            let after = expected(&case, &before);
            let mut state = before.clone();
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "{} delta={delta:#x}",
                case.name
            );
            assert_eq!(state, after, "{} delta={delta:#x}", case.name);
        }
    }
}

#[test]
fn alias_completion_covers_every_reachable_word() {
    let mut captured = 0;
    for case in [cases()[0], cases()[6], cases()[8], cases()[9]] {
        let artifact = Fixture::artifact(PC, &bytes(&case), Fixture::x64_target(false));
        let mut fixture = Fixture::new(CAPACITY);
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index != 0 && index % 16 == 0 {
                drop(fixture);
                fixture = Fixture::new(CAPACITY);
            }
            let before = input(&fixture, &case, 0);
            let after = expected(&case, &before);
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
                    assert_eq!(
                        &state,
                        if state.pc == after.pc {
                            &after
                        } else {
                            &before
                        },
                        "{} offset={offset}",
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
    eprintln!("x64 atomic alias BRK captured={captured}");
}
