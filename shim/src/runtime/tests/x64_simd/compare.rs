//! UCOMI/COMI 的独立浮点比较、NaN invalid 与故障恢复模型。
use super::*;
use crate::ir::{VectorCompare, Width};

#[derive(Clone, Copy, Debug)]
struct Case {
    prefix: Option<u8>,
    opcode: u8,
    kind: VectorCompare,
    width: Width,
}

const CASES: [Case; 4] = [
    Case {
        prefix: None,
        opcode: 0x2e,
        kind: VectorCompare::Unordered,
        width: Width::Word,
    },
    Case {
        prefix: Some(0x66),
        opcode: 0x2e,
        kind: VectorCompare::Unordered,
        width: Width::Double,
    },
    Case {
        prefix: None,
        opcode: 0x2f,
        kind: VectorCompare::Ordered,
        width: Width::Word,
    },
    Case {
        prefix: Some(0x66),
        opcode: 0x2f,
        kind: VectorCompare::Ordered,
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

    fn nan(self, index: usize) -> bool {
        let bits = self.bits(index);
        let (exponent, fraction, shift) = if self.width == Width::Word {
            (0xff, 0x7f_ffff, 23)
        } else {
            (0x7ff, 0xf_ffff_ffff_ffff, 52)
        };
        ((bits >> shift) & exponent) == exponent && (bits & fraction) != 0
    }

    fn signaling(self, index: usize) -> bool {
        self.nan(index)
            && self.bits(index) & (1 << if self.width == Width::Word { 22 } else { 51 }) == 0
    }

    fn invalid(self, left: usize, right: usize) -> bool {
        match self.kind {
            VectorCompare::Unordered => self.signaling(left) || self.signaling(right),
            VectorCompare::Ordered => self.nan(left) || self.nan(right),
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
        if self.invalid(left, right) {
            after.mxcsr |= 1;
        }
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
fn unmasked_nan_invalid_is_a_precise_sigfpe_without_flag_commit() {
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
                if !case.invalid(nan, 3) {
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                    assert_eq!(actual, case.expected(&before, nan, 3));
                    continue;
                }
                let mut expected = before;
                expected.exit = ExitKind::X64InvalidOperation.encode(bytes.len() as u8);
                let Stop::Fault(fault) = stop else {
                    panic!("unmasked NaN did not fault")
                };
                assert_eq!(
                    (fault.signal(), fault.code(), fault.address()),
                    (libc::SIGFPE, linux_raw_sys::general::FPE_FLTINV as i32, PC)
                );
                assert_eq!(actual, expected);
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
        let point = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .unwrap();
        fixture.write_bytes(SLOT as usize, &case.input(3));
        for (offset, after) in [(point.start, false), (point.end, true)] {
            let code = fixture.publish(artifact.with_trap(offset as usize));
            let mut actual = state(&fixture);
            actual.q[1] = case.input(2);
            actual.q[3] = case.input(3);
            let before = actual.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("trap did not fire at {offset}")
            };
            assert_eq!(fault.signal(), libc::SIGTRAP);
            if after {
                assert_eq!(actual, case.expected(&before, 2, 3));
            } else {
                assert_eq!(actual, before);
            }
        }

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
    }
}
