//! UCOMI/COMI 的独立浮点比较与故障恢复模型；IE 只在原生 FPSR 累计（Box64 默认）。
use super::*;
use crate::ir::Width;

#[derive(Clone, Copy, Debug)]
struct Case {
    prefix: Option<u8>,
    opcode: u8,
    width: Width,
}

const CASES: [Case; 4] = [
    Case {
        prefix: None,
        opcode: 0x2e,
        width: Width::Word,
    },
    Case {
        prefix: Some(0x66),
        opcode: 0x2e,
        width: Width::Double,
    },
    Case {
        prefix: None,
        opcode: 0x2f,
        width: Width::Word,
    },
    Case {
        prefix: Some(0x66),
        opcode: 0x2f,
        width: Width::Double,
    },
];
const VALUES: [(u32, u64); 8] = [
    (0xc000_0000, 0xc000_0000_0000_0000),
    (0x8000_0000, 0x8000_0000_0000_0000),
    (0, 0),
    (0x3f80_0000, 0x3ff0_0000_0000_0000),
    (0x7f80_0000, 0x7ff0_0000_0000_0000),
    (0xff80_0000, 0xfff0_0000_0000_0000),
    (0x7fc0_0001, 0x7ff8_0000_0000_0001),
    (0x7f80_0001, 0x7ff0_0000_0000_0001),
];

impl Case {
    fn bytes(self, memory: bool) -> Vec<u8> {
        let mut bytes: Vec<_> = self.prefix.into_iter().collect();
        bytes.extend([0x0f, self.opcode, if memory { 0x0b } else { 0xcb }]);
        bytes
    }

    fn bytes_width(self) -> usize {
        if self.width == Width::Word { 4 } else { 8 }
    }

    fn bits(self, index: usize) -> u64 {
        if self.width == Width::Word {
            u64::from(VALUES[index].0)
        } else {
            VALUES[index].1
        }
    }

    fn input(self, index: usize) -> [u8; 16] {
        let mut input = [0; 16];
        input[..self.bytes_width()]
            .copy_from_slice(&self.bits(index).to_le_bytes()[..self.bytes_width()]);
        input
    }

    fn value(self, index: usize) -> f64 {
        if self.width == Width::Word {
            f32::from_bits(VALUES[index].0) as f64
        } else {
            f64::from_bits(VALUES[index].1)
        }
    }

    fn expected(self, before: &Frame, left: usize, right: usize) -> Frame {
        let mut after = finish(before, self.bytes(false).len());
        let flags = match self.value(left).partial_cmp(&self.value(right)) {
            Some(core::cmp::Ordering::Less) => 1,
            Some(core::cmp::Ordering::Equal) => 0x40,
            Some(core::cmp::Ordering::Greater) => 0,
            None => 0x45,
        };
        after.flags = (before.flags & !0x8d5) | flags;
        after.deferred = [0; 4];
        // 同 Box64 默认：FCMP/FCMPE 的 IE 只累计在 FPSR，不并入 MXCSR。
        after
    }
}

#[test]
fn scalar_compares_cover_all_value_classes_and_memory_sources() {
    for case in CASES {
        for memory in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = case.bytes(memory);
            let code = fixture.code(PC, &bytes);
            for left in 0..VALUES.len() {
                for right in 0..VALUES.len() {
                    let input = case.input(right);
                    fixture.write_bytes(SLOT as usize, &input);
                    let mut actual = state(&fixture);
                    actual.q[1] = case.input(left);
                    actual.q[3] = case.input(right);
                    let expected = case.expected(&actual, left, right);
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "case={case:?} memory={memory} left={left} right={right}"
                    );
                    assert_eq!(
                        actual, expected,
                        "memory={memory} left={left} right={right}"
                    );
                }
            }
        }
    }
}

#[test]
fn scalar_compare_invalidates_previous_integer_flag_knowledge() {
    for case in CASES {
        let mut fixture = Fixture::new(CAPACITY);
        let mut bytes = vec![0x85, 0xd2];
        bytes.extend(case.bytes(false));
        bytes.extend([0x0f, 0x96, 0xc0]);
        let code = fixture.code(PC, &bytes);
        let mut before = state(&fixture);
        before.gpr[2] = 1;
        before.q[1] = case.input(2);
        before.q[3] = case.input(3);
        let mut expected = case.expected(&before, 2, 3);
        expected.pc = before.pc + bytes.len() as u64;
        expected.gpr[0] = (before.gpr[0] & !0xff) | 1;
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected);
    }
}

#[test]
fn unmasked_nan_invalid_does_not_fault_on_the_native_compare() {
    for case in CASES {
        for nan in [6, 7] {
            for memory in [false, true] {
                let mut fixture = Fixture::new(CAPACITY);
                let bytes = case.bytes(memory);
                let code = fixture.code(PC, &bytes);
                fixture.write_bytes(SLOT as usize, &case.input(3));
                let mut actual = state(&fixture);
                actual.q[1] = case.input(nan);
                actual.q[3] = case.input(3);
                actual.mxcsr &= !0x80;
                let before = actual.clone();
                let stop = fixture.execute(&code, &mut actual);
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                actual.fpsr = before.fpsr;
                assert_eq!(actual, case.expected(&before, nan, 3));
            }
        }
    }
}

#[test]
fn scalar_compare_read_faults_and_commit_points_preserve_or_complete_once() {
    for case in CASES {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = case.bytes(true);
        let artifact = Fixture::artifact(PC, &bytes, target());
        fixture.write_bytes(SLOT as usize, &case.input(3));
        fixture.trap_memory_commit_points(&artifact, FrameCompare::Exact, |fixture| {
            let mut before = state(fixture);
            before.q[1] = case.input(2);
            before.q[3] = case.input(3);
            let after = case.expected(&before, 2, 3);
            (before, after)
        });

        let precise = Fixture::artifact(PC, &bytes, target().with_x64_fast_nan(false));
        fixture.write_bytes(SLOT as usize, &case.input(7));
        fixture.trap_memory_commit_points(&precise, FrameCompare::NATIVE_FP, |fixture| {
            let mut before = state(fixture);
            before.q[1] = case.input(2);
            let mut after = case.expected(&before, 2, 7);
            after.mxcsr |= 1;
            (before, after)
        });

        let code = fixture.code(PC, &bytes);
        let mut actual = state(&fixture);
        actual.q[1] = case.input(2);
        actual.q[3] = case.input(3);
        actual.gpr[3] = CAPACITY as u64 - 2;
        let before = actual.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("out-of-window comparison did not fault")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(actual, before);
        drop(fixture);

        let mut with_deferred = vec![0x83, 0xe8, 1]; // sub eax, 1（留下活跃延迟记录）
        with_deferred.extend_from_slice(&bytes);
        Fixture::every_word_resumes_with(
            CAPACITY,
            PC,
            0x10000,
            &with_deferred,
            target().with_x64_fast_nan(false),
            |fixture, frame| {
                frame.gpr[3] = SLOT;
                frame.q[1] = case.input(2);
                fixture.write_bytes(SLOT as usize, &case.input(7));
            },
        );
    }
}

#[test]
fn carry_after_a_scalar_compare_comes_from_nzcv_without_branching() {
    // CSET X26, LT：FCMP 之后的 x86 CF。
    let cset = 0x9a9f_a7fa_u32.to_le_bytes();
    for case in CASES {
        // SBB EAX,-1 加上 1-CF；ADC ECX,0 加上 CF。
        for (carry, register, base, adds) in [
            ([0x83, 0xd8, 0xff], 0, 10_u64, false),
            ([0x83, 0xd1, 0x00], 1, 20, true),
        ] {
            let mut bytes = case.bytes(false);
            bytes.extend(carry);
            let artifact = Fixture::artifact(PC, &bytes, target());
            assert!(artifact.code().as_chunks::<4>().0.contains(&cset));
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.code(PC, &bytes);
            for left in 0..VALUES.len() {
                for right in 0..VALUES.len() {
                    let mut actual = state(&fixture);
                    actual.q[1] = case.input(left);
                    actual.q[3] = case.input(right);
                    actual.gpr[register] = base;
                    let cf = u64::from(matches!(
                        case.value(left).partial_cmp(&case.value(right)),
                        Some(core::cmp::Ordering::Less) | None
                    ));
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    let expected = if adds { base + cf } else { base + 1 - cf };
                    assert_eq!(
                        actual.gpr[register], expected,
                        "case={case:?} left={left} right={right}"
                    );
                }
            }
        }
    }
}
