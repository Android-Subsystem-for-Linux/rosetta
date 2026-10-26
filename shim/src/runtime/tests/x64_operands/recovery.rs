use super::*;
use extension::Extension;
use memory::MemoryCase;

pub(super) struct RegisterCase {
    pub name: String,
    pub bytes: Vec<u8>,
    pub before: Frame,
    pub expected: Frame,
    pub undefined: u64,
}

impl RegisterCase {
    pub fn arithmetic(op: Alu, bits: u8, left: u64, right: u64) -> Self {
        let destination = if bits == 8 {
            Lane::high(0)
        } else {
            Lane::low(0)
        };
        let source = Lane::low(3);
        let bytes = op.registers(bits, destination, source, false);
        let mut before = initial();
        destination.write(&mut before, bits, left);
        source.write(&mut before, bits, right);
        let (result, flags) = op.outcome(bits, left, right, before.flags);
        let mut expected = after(&before, &bytes);
        if op.writes() {
            destination.write(&mut expected, bits, result);
        }
        expected.flags = flags;
        Self {
            name: format!("alu-{op:?}-{bits}-{left:x}-{right:x}"),
            bytes,
            before,
            expected,
            undefined: op.undefined_flags(),
        }
    }

    pub fn high_move(register: u8, high_destination: bool) -> Self {
        let (destination, source) = if high_destination {
            (Lane::high(register), Lane::low(register))
        } else {
            (Lane::low(register), Lane::high(register))
        };
        let bytes = vec![0x88, 0xc0 | (source.encoded() << 3) | destination.encoded()];
        let mut before = initial();
        before.gpr[register as usize] = 0xfedc_ba98_7654_8123;
        let mut expected = after(&before, &bytes);
        destination.write(&mut expected, 8, source.read(&before, 8));
        Self {
            name: format!("high-move-{register}-{high_destination}"),
            bytes,
            before,
            expected,
            undefined: 0,
        }
    }

    pub fn extending(extension: Extension, high_source: bool) -> Self {
        let source = if high_source {
            Lane::high(0)
        } else {
            Lane::low(0)
        };
        let bytes = extension.bytes(0, source, false);
        let mut before = initial();
        let value = 1u64 << (extension.from - 1);
        source.write(&mut before, extension.from, value);
        let mut expected = after(&before, &bytes);
        Lane::low(0).write(&mut expected, extension.to, extension.value(value));
        Self {
            name: format!(
                "extend-{}-{}-{}-{high_source}",
                extension.from, extension.to, extension.signed
            ),
            bytes,
            before,
            expected,
            undefined: 0,
        }
    }

    pub fn all() -> Vec<Self> {
        let mut cases = Vec::new();
        for bits in [8, 16] {
            for op in x64_integer::OPERATIONS {
                for (left, right) in [((1u64 << bits) - 1, 1), (1 << (bits - 1), 1)] {
                    cases.push(Self::arithmetic(op, bits, left, right));
                }
            }
        }
        for register in 0..4 {
            for high in [false, true] {
                cases.push(Self::high_move(register, high));
            }
        }
        for extension in Extension::cases() {
            cases.push(Self::extending(extension, false));
            if extension.from == 8 && extension.to != 64 {
                cases.push(Self::extending(extension, true));
            }
        }
        cases
    }

    pub fn check(&self, state: &Frame) {
        assert!(
            state.pc == self.before.pc || state.pc == self.expected.pc,
            "{} pc={:#x}",
            self.name,
            state.pc
        );
        let committed = state.pc == self.expected.pc;
        assert_frame(
            state,
            if committed {
                &self.expected
            } else {
                &self.before
            },
            if committed { self.undefined } else { 0 },
        );
    }
}

#[test]
fn every_reachable_register_word_recovers_a_complete_before_or_after_instruction() {
    let mut arena = Arena::new(4 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let (mut captured, mut unreached) = (0, 0);
    for case in RegisterCase::all() {
        let artifact = artifact(&case.bytes);
        for offset in (0..artifact.code().len()).step_by(4) {
            let code = arena.publish(Arc::new(artifact.with_trap(offset))).unwrap();
            let mut state = case.before.clone();
            // SAFETY: Only the finite register fragment contains BRK; there is no guest memory.
            match unsafe { thread.run(&code, &mut state, 0) }.unwrap() {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name
                    );
                    case.check(&state);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_frame(&state, &case.expected, case.undefined);
                    unreached += 1;
                }
                stop => panic!("{} offset={offset}: {stop:?}", case.name),
            }
        }
    }
    assert!(captured > 100);
    eprintln!("x64 operand register BRK captured={captured}; unreachable_not_passed={unreached}");
}

#[test]
fn every_reachable_memory_word_recovers_committed_data_without_repeating_the_access() {
    let mut arena = Arena::new(4 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut memory = Bytes([0xc3; 4096]);
    let base = memory.as_mut_ptr() as u64;
    let (mut captured, mut unreached) = (0, 0);
    for case in MemoryCase::all() {
        let artifact = artifact(&case.bytes);
        let memory_end = case.memory_end(&artifact);
        for offset in (0..artifact.code().len()).step_by(4) {
            memory.fill(0xc3);
            memory[0x180..0x188].copy_from_slice(&0x8877_6655_4433_2280u64.to_le_bytes());
            let before = case.input(base, 0x180);
            let value = 0x8877_6655_4433_2280 & (u64::MAX >> (64 - case.from()));
            let expected = case.expected(&before, value);
            let mut data = memory.to_vec();
            let mut state = before.clone();
            let code = arena.publish(Arc::new(artifact.with_trap(offset))).unwrap();
            // SAFETY: The aligned array owns the full transfer; only the generated word is trapped.
            match unsafe { thread.run(&code, &mut state, base) }.unwrap() {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name
                    );
                    let committed = offset >= memory_end;
                    assert_frame(&state, if committed { &expected } else { &before }, 0);
                    if committed {
                        case.committed_bytes(&before, &mut data);
                    }
                    assert_eq!(&memory[..], data, "{} offset={offset}", case.name);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_frame(&state, &expected, 0);
                    unreached += 1;
                }
                stop => panic!("{} offset={offset}: {stop:?}", case.name),
            }
        }
    }
    assert!(captured > 100);
    eprintln!("x64 operand memory BRK captured={captured}; unreachable_not_passed={unreached}");
}
