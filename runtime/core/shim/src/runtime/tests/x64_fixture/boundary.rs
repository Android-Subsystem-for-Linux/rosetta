//! 单指令与多指令片段的逐字 BRK 边界验证驱动。
use super::*;

#[derive(Clone, Copy, Debug)]
pub(in crate::runtime::tests) enum FrameCompare {
    Exact,
    Architectural,
    ArchitecturalExit,
    FpsrMask(u64),
}

impl FrameCompare {
    pub const NATIVE_FP: Self = Self::FpsrMask(0xbf);

    pub fn assert_eq(self, actual: &Frame, expected: &Frame, details: &str) {
        match self {
            Self::Exact => assert_eq!(actual, expected, "{details}"),
            Self::Architectural => assert_eq!(
                architectural(actual.clone()),
                architectural(expected.clone()),
                "{details}"
            ),
            Self::ArchitecturalExit => {
                assert!(
                    actual.exit == expected.exit || actual.exit == ExitKind::Fallthrough.encode(0),
                    "{details}: unexpected exit {:#x}",
                    actual.exit
                );
                assert_eq!(
                    architectural(actual.clone()),
                    architectural(expected.clone()),
                    "{details}"
                );
            }
            Self::FpsrMask(mask) => {
                let mut actual = actual.clone();
                let mut expected = expected.clone();
                actual.fpsr &= !mask;
                expected.fpsr &= !mask;
                assert_eq!(actual, expected, "{details}");
            }
        }
    }
}

pub(in crate::runtime::tests) struct BoundarySnapshot {
    pub before: Frame,
    pub after: Frame,
    pub before_memory: Option<Vec<u8>>,
    pub after_memory: Option<Vec<u8>>,
}

impl BoundarySnapshot {
    pub fn registers(before: Frame, after: Frame) -> Self {
        Self {
            before,
            after,
            before_memory: None,
            after_memory: None,
        }
    }

    pub fn unchanged(before: Frame, after: Frame, memory: Vec<u8>) -> Self {
        Self {
            before,
            after,
            before_memory: Some(memory),
            after_memory: None,
        }
    }

    pub fn memory(
        before: Frame,
        after: Frame,
        before_memory: Vec<u8>,
        after_memory: Vec<u8>,
    ) -> Self {
        Self {
            before,
            after,
            before_memory: Some(before_memory),
            after_memory: Some(after_memory),
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::runtime::tests) struct BoundaryOptions<'a> {
    pub label: &'a str,
    pub compare: FrameCompare,
    pub commit_offset: Option<usize>,
    pub verify_completion: bool,
    pub capture_trapped: bool,
}

impl<'a> BoundaryOptions<'a> {
    const fn new(label: &'a str, compare: FrameCompare) -> Self {
        Self {
            label,
            compare,
            commit_offset: None,
            verify_completion: false,
            capture_trapped: false,
        }
    }

    pub const fn exact(label: &'a str) -> Self {
        Self::new(label, FrameCompare::Exact)
    }

    pub const fn architectural(label: &'a str) -> Self {
        Self::new(label, FrameCompare::Architectural)
    }

    pub const fn architectural_exit(label: &'a str) -> Self {
        Self::new(label, FrameCompare::ArchitecturalExit)
    }

    pub const fn native_fp(label: &'a str) -> Self {
        Self::new(label, FrameCompare::NATIVE_FP)
    }

    pub const fn fpsr_mask(label: &'a str, mask: u64) -> Self {
        Self::new(label, FrameCompare::FpsrMask(mask))
    }

    pub const fn with_commit_offset(mut self, offset: usize) -> Self {
        self.commit_offset = Some(offset);
        self
    }

    pub const fn verify_completion(mut self) -> Self {
        self.verify_completion = true;
        self
    }

    pub const fn capture_trapped(mut self) -> Self {
        self.capture_trapped = true;
        self
    }
}

#[derive(Clone, Copy)]
pub(in crate::runtime::tests) struct TrapConfig<'a> {
    pub label: &'a str,
    pub exit: ExitKind,
    pub capture_trapped: bool,
}

impl<'a> TrapConfig<'a> {
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            exit: ExitKind::Fallthrough,
            capture_trapped: false,
        }
    }

    pub const fn with_exit(mut self, exit: ExitKind) -> Self {
        self.exit = exit;
        self
    }

    pub const fn capture_trapped(mut self) -> Self {
        self.capture_trapped = true;
        self
    }
}

impl Fixture {
    /// 每个原生字注入 BRK 并分发给自定义陷阱/正常离场断言，自动刷新代码区容量。
    pub fn for_each_trap_word<T>(
        &mut self,
        artifact: &Artifact,
        config: TrapConfig<'_>,
        mut prepare: impl FnMut(&mut Self) -> (Frame, T),
        mut on_trap: impl FnMut(&mut Self, usize, Frame, T),
        mut on_exit: impl FnMut(&mut Self, usize, Frame, T),
    ) -> usize {
        let mut captured = 0;
        for offset in (0..artifact.code().len()).step_by(4) {
            self.ensure_arena(artifact.code().len());
            let (mut state, context) = prepare(self);
            let trapped = artifact.with_trap(offset);
            if config.capture_trapped {
                capture(&trapped);
            }
            let code = self.publish(trapped);
            match self.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        config.label
                    );
                    on_trap(self, offset, state, context);
                    captured += 1;
                }
                Stop::Boundary(kind) if kind == config.exit => {
                    on_exit(self, offset, state, context);
                }
                other => panic!("{} offset={offset}: {other:?}", config.label),
            }
        }
        assert!(captured > 0, "{}: no trapped word reached", config.label);
        captured
    }

    /// 单指令严格边界校验：每个可达原生字注入 BRK，断言现场精确落在 `before` 或 `after`
    /// 一侧（含可选 `commit_offset`、内存快照与未命中分支的完成态断言）。
    pub fn every_word_matches_boundary(
        &mut self,
        artifact: &Artifact,
        options: BoundaryOptions<'_>,
        mut prepare: impl FnMut(&mut Self) -> BoundarySnapshot,
    ) -> usize {
        let config = TrapConfig {
            label: options.label,
            exit: ExitKind::Fallthrough,
            capture_trapped: options.capture_trapped,
        };
        self.for_each_trap_word(
            artifact,
            config,
            |fixture| {
                let snapshot = prepare(fixture);
                (snapshot.before.clone(), snapshot)
            },
            |fixture, offset, state, snapshot| {
                let committed = state.pc == snapshot.after.pc;
                if let Some(commit) = options.commit_offset {
                    assert_eq!(
                        committed,
                        offset >= commit,
                        "{} offset={offset} commit={commit}",
                        options.label
                    );
                }
                let details = format!("{} offset={offset} committed={committed}", options.label);
                let expected = if committed {
                    &snapshot.after
                } else {
                    &snapshot.before
                };
                options.compare.assert_eq(&state, expected, &details);
                let expected_memory = if committed {
                    snapshot
                        .after_memory
                        .as_deref()
                        .or(snapshot.before_memory.as_deref())
                } else {
                    snapshot.before_memory.as_deref()
                };
                if let Some(memory) = expected_memory {
                    assert_eq!(fixture.bytes(), memory, "{details}");
                }
            },
            |fixture, offset, state, snapshot| {
                if !options.verify_completion {
                    return;
                }
                let details = format!("{} offset={offset} completion", options.label);
                options.compare.assert_eq(&state, &snapshot.after, &details);
                let expected_memory = snapshot
                    .after_memory
                    .as_deref()
                    .or(snapshot.before_memory.as_deref());
                if let Some(memory) = expected_memory {
                    assert_eq!(fixture.bytes(), memory, "{details}");
                }
            },
        )
    }

    /// 验证指令有且仅有精确的单字访存区间，且每个可达原生字注入 BRK 后精确落在 `before` 或
    /// `after` 一侧（访存指令前必未提交，提交点前后与双状态冷提交窗口均被覆盖）。
    pub fn trap_memory_commit_points(
        &mut self,
        artifact: &Artifact,
        compare: FrameCompare,
        mut prepare: impl FnMut(&mut Self) -> (Frame, Frame),
    ) {
        let memory_point = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .expect("memory state point");
        assert_eq!(
            memory_point.end - memory_point.start,
            4,
            "memory state point must cover a single memory instruction"
        );
        let mut saw_memory_start = false;
        let mut saw_committed = false;
        self.for_each_trap_word(
            artifact,
            TrapConfig::new("memory-commit"),
            |fixture| {
                let (before, after) = prepare(fixture);
                (before.clone(), (before, after))
            },
            |_fixture, offset, actual, (before, after)| {
                let committed = actual.pc == after.pc;
                if offset == memory_point.start as usize {
                    assert!(
                        !committed,
                        "memory access start offset={offset} must not be committed"
                    );
                    saw_memory_start = true;
                }
                if committed {
                    saw_committed = true;
                }
                let details = format!("commit_point offset={offset} committed={committed}");
                compare.assert_eq(&actual, if committed { &after } else { &before }, &details);
            },
            |_fixture, offset, actual, (_before, after)| {
                let details = format!("commit_point offset={offset} completion");
                compare.assert_eq(&actual, &after, &details);
            },
        );
        assert!(
            saw_memory_start,
            "memory access instruction was not reached"
        );
        assert!(saw_committed, "no committed recovery point was reached");
    }
}
