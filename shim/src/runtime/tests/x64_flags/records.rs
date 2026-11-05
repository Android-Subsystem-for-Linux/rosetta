//! 不同延迟记录的手算边界向量；条件分派与冷边界必须观察同一组架构标志。
use super::*;
use crate::ir::{
    Binary, BitCountKind, CarryBinaryKind, DoubleShiftKind, MultiplyKind, RotateKind, ShiftKind,
    Width,
};

#[derive(Clone, Copy)]
pub(super) struct Record {
    pub name: &'static str,
    pub deferred: [u64; 4],
    pub flags: u64,
    pub input_flags: u64,
}

impl Record {
    const fn new(name: &'static str, deferred: [u64; 4], flags: u64) -> Self {
        Self {
            name,
            deferred,
            flags,
            input_flags: 0x10,
        }
    }

    pub fn frame(self) -> Frame {
        let mut state = frame(Isa::X64);
        state.flags = OPAQUE | self.input_flags;
        state.deferred = self.deferred;
        state
    }
}

pub(super) const RECORDS: &[Record] = &[
    Record {
        name: "materialized",
        deferred: [0; 4],
        flags: 0x8d5,
        input_flags: 0x8d5,
    },
    Record::new(
        "add-byte-wrap",
        [255, 1, 0, Binary::Add.flag_tag(Width::Byte)],
        0x55,
    ),
    Record::new(
        "shift-left-byte-at-width",
        [1, 8, 0, ShiftKind::Left.flag_tag(Width::Byte)],
        0x45,
    ),
    Record::new(
        "shift-right-half-at-width",
        [0x8000, 16, 0, ShiftKind::Right.flag_tag(Width::Half)],
        0x45,
    ),
    Record::new(
        "arithmetic-byte-saturates",
        [0x80, 8, 0xff, ShiftKind::Arithmetic.flag_tag(Width::Byte)],
        0x85,
    ),
    Record::new(
        "shift-word-one",
        [0x8000_0000, 1, 0, ShiftKind::Left.flag_tag(Width::Word)],
        0x845,
    ),
    Record::new(
        "adc-word-wrap",
        [
            u32::MAX as u64,
            0,
            0,
            CarryBinaryKind::Add.flag_tag(Width::Word) | 0x40,
        ],
        0x55,
    ),
    Record::new(
        "adc-byte-overflow",
        [
            0x7f,
            0,
            0x80,
            CarryBinaryKind::Add.flag_tag(Width::Byte) | 0x40,
        ],
        0x890,
    ),
    Record::new(
        "sbb-half-borrow",
        [
            0,
            0,
            0xffff,
            CarryBinaryKind::Subtract.flag_tag(Width::Half) | 0x40,
        ],
        0x95,
    ),
    Record::new(
        "sbb-double-overflow",
        [
            1 << 63,
            0,
            (1 << 63) - 1,
            CarryBinaryKind::Subtract.flag_tag(Width::Double) | 0x40,
        ],
        0x814,
    ),
    Record::new(
        "rol-preserves-status",
        [1 << 63, 0xd441, 1, RotateKind::Left.flag_tag(Width::Double)],
        0x8d5,
    ),
    Record::new(
        "ror-preserves-zero-sign",
        [1, 0x1041, 0x8000, RotateKind::Right.flag_tag(Width::Half)],
        0x811,
    ),
    Record::new(
        "rcl-zero-count-old-carry",
        [
            0x80,
            0x4100,
            0x80,
            RotateKind::CarryLeft.flag_tag(Width::Byte),
        ],
        0x41,
    ),
    Record::new(
        "rcr-large-count-old-carry",
        [
            1,
            0x813f,
            0x1234,
            RotateKind::CarryRight.flag_tag(Width::Half),
        ],
        0x81,
    ),
    Record::new(
        "shld-half-count-clamps",
        [1, 31, 3, DoubleShiftKind::Left.flag_tag(Width::Half)],
        0x5,
    ),
    Record::new(
        "shrd-word-overflow",
        [
            0x8000_0000,
            1,
            0x4000_0000,
            DoubleShiftKind::Right.flag_tag(Width::Word),
        ],
        0x804,
    ),
    Record::new(
        "bsf-one-is-not-zero",
        [1, 0, 0, BitCountKind::ScanForward.flag_tag(Width::Half)],
        0x4,
    ),
    Record::new(
        "multiply-high-overflow",
        [1, 0, 0, MultiplyKind::Unsigned.flag_tag(Width::Double)],
        0x845,
    ),
    Record {
        name: "shift-zero-count-keeps-flags",
        deferred: [0x80, 32, 0, ShiftKind::Left.flag_tag(Width::Byte)],
        flags: 0x8d5,
        input_flags: 0x8d5,
    },
    Record {
        name: "double-shift-zero-count-keeps-flags",
        deferred: [1, 64, 0, DoubleShiftKind::Left.flag_tag(Width::Half)],
        flags: 0x8d5,
        input_flags: 0x8d5,
    },
];

#[test]
fn outlined_record_paths_keep_each_consumers_pc_and_prior_writes() {
    let mut execution = ExecutionThread::new().unwrap();
    let mut cold_origins = std::collections::BTreeSet::new();
    for name in [
        "adc-byte-overflow",
        "rol-preserves-status",
        "shrd-word-overflow",
    ] {
        let record = RECORDS.iter().find(|record| record.name == name).unwrap();
        let artifact = Compiler::compile(
            Source::new(
                Isa::X64,
                0x1000,
                [0x0f, 0x90, 0xc0, 0x0f, 0x94, 0xc1, 0x90].as_slice(),
            )
            .unwrap(),
            target(),
        )
        .unwrap();
        let first_exit = artifact
            .state_points()
            .iter()
            .find(|point| {
                matches!(
                    point.pc,
                    crate::recovery::Pc::Exit
                        | crate::recovery::Pc::Target
                        | crate::recovery::Pc::TargetConstant(_)
                )
            })
            .unwrap()
            .start as usize;
        let mut arena = Arena::new(4 << 20).unwrap();
        let mut original = record.frame();
        original.pc = 0x1000;
        let mut before = original.clone();
        before.flags = OPAQUE | record.flags;
        before.deferred = [0; 4];
        let mut first = before.clone();
        first.pc = 0x1003;
        first.gpr[0] = (first.gpr[0] & !0xff) | u64::from(record.flags & 0x800 != 0);
        let mut second = first.clone();
        second.pc = 0x1006;
        second.gpr[1] = (second.gpr[1] & !0xff) | u64::from(record.flags & 0x40 != 0);
        for offset in (0..artifact.code().len()).step_by(4) {
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = arena.publish(Arc::new(trapped)).unwrap();
            let mut actual = original.clone();
            // SAFETY: 片段只写 AL/CL，不访问 guest 内存；所有产物在执行期间存活。
            let stop = unsafe { execution.run(&code, &mut actual, 0) }.unwrap();
            let mut expected = match actual.pc {
                0x1000 => before.clone(),
                0x1003 => first.clone(),
                0x1006 | 0x1007 => second.clone(),
                pc => panic!("{name} offset={offset}: pc={pc:#x}"),
            };
            expected.pc = actual.pc;
            expected.exit = actual.exit;
            assert_eq!(actual, expected, "{name} offset={offset}");
            match stop {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP);
                    // 公共出口也位于首次 Exit 之后，只统计这两个条件使用点。
                    if offset > first_exit && matches!(actual.pc, 0x1000 | 0x1003) {
                        cold_origins.insert(actual.pc);
                    }
                }
                Stop::Boundary(ExitKind::Fallthrough) => assert_eq!(actual.pc, 0x1007),
                other => panic!("{name} offset={offset}: {other:?}"),
            }
        }
    }
    assert_eq!(
        cold_origins,
        std::collections::BTreeSet::from([0x1000, 0x1003])
    );
}

#[test]
fn all_conditions_and_flag_patches_observe_the_record_semantics() {
    let mut failures = Vec::new();
    for condition in CONDITIONS {
        let code = executable(Isa::X64, &condition.bytes(&[]));
        for case in RECORDS {
            for carry in [None, Some(false), Some(true)] {
                for zero in [None, Some(false), Some(true)] {
                    let mut state = case.frame();
                    let mut flags = OPAQUE | case.flags;
                    if let Some(value) = carry {
                        state.deferred[3] |= 0x1000 | (u64::from(value) << 13);
                        flags = (flags & !1) | u64::from(value);
                    }
                    if let Some(value) = zero {
                        state.deferred[3] |= 0x4000 | (u64::from(value) << 15);
                        flags = (flags & !0x40) | (u64::from(value) << 6);
                    }
                    let (mut expected, exit) = condition.expected(&state, 0, flags);
                    expected.exit = exit.encode(if exit == ExitKind::Jump { 2 } else { 0 });
                    // SAFETY: 有限 Jcc 片段不访问 guest 内存。
                    let stop = unsafe { run(&code, &mut state, 0) }.unwrap();
                    if stop != exit || state != expected {
                        failures.push(format!("{} {} carry={carry:?} zero={zero:?}: stop={stop:?}, pc={:#x}/{:#x}, flags={:#x}/{:#x}",
                            case.name, condition.name, state.pc, expected.pc, state.flags, expected.flags));
                    }
                }
            }
        }
    }
    for failure in &failures {
        eprintln!("{failure}");
    }
    assert!(
        failures.is_empty(),
        "{} record/condition mismatches",
        failures.len()
    );
}
