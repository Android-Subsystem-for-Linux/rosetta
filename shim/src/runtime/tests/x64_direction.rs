//! CLD/STD 的 DF 提交和字符串联动。
use super::x64_fixture::Fixture;
use super::*;

const PC: u64 = 0x7000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SRC: u64 = 0x2000;
const DST: u64 = 0x4000;

fn finish(mut state: Frame, length: usize) -> Frame {
    state.pc = PC + length as u64;
    state.exit = ExitKind::Fallthrough.encode(0);
    state
}

#[test]
fn direction_flag_commits_without_losing_deferred_arithmetic() {
    let mut fixture = Fixture::new(CAPACITY);
    for (byte, set) in [(0xfc, false), (0xfd, true)] {
        let code = fixture.code(PC, &[byte]);
        let mut before = fixture.state(PC, STACK);
        before.flags = if set { 0x202 } else { 0x602 };
        before.deferred = [
            0,
            1,
            u64::from(u32::MAX),
            crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
        ];
        let mut old = before.clone();
        old.materialize_flags().unwrap();
        let mut after = before.clone();
        after.flags = (old.flags & !0x400) | if set { 0x400 } else { 0 };
        after.deferred = [0; 4];
        after = finish(after, 1);
        let mut state = before;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after);
    }
}

#[test]
fn cld_and_std_drive_real_rep_movsb() {
    for (prefix, df) in [(0xfc, false), (0xfd, true)] {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = [prefix, 0xf3, 0xa4];
        let code = fixture.code(PC, &bytes);
        let mut before = fixture.state(PC, STACK);
        before.gpr[1] = 2;
        before.gpr[6] = if df { SRC + 2 } else { SRC };
        before.gpr[7] = if df { DST + 2 } else { DST };
        before.flags = if df { 0x202 } else { 0x602 };
        fixture.write_bytes(SRC as usize, &[0x11, 0x22, 0x33, 0x44]);
        let mut state = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[1], 0);
        assert_eq!(state.gpr[6], if df { SRC } else { SRC + 2 });
        assert_eq!(state.gpr[7], if df { DST } else { DST + 2 });
        assert_eq!(state.flags & 0x400, if df { 0x400 } else { 0 });
        assert_eq!(
            &fixture.bytes()[DST as usize..DST as usize + 4],
            if df {
                &[0, 0x22, 0x33, 0]
            } else {
                &[0x11, 0x22, 0, 0]
            }
        );
    }
}

#[test]
fn every_reachable_direction_word_restores_old_or_new_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for (byte, set) in [(0xfc, false), (0xfd, true)] {
        let artifact = Fixture::artifact(PC, &[byte], Fixture::x64_target(false));
        for offset in (0..artifact.code().len()).step_by(4) {
            let mut before = fixture.state(PC, STACK);
            before.flags = if set { 0x202 } else { 0x602 };
            before.deferred = [
                0,
                1,
                u64::from(u32::MAX),
                crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
            ];
            let mut old = before.clone();
            old.materialize_flags().unwrap();
            let mut after = before.clone();
            after.flags = (old.flags & !0x400) | if set { 0x400 } else { 0 };
            after.deferred = [0; 4];
            after = finish(after, 1);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "set={set} offset={offset}");
                    let committed = state.pc == after.pc;
                    let mut expected = if committed {
                        after.clone()
                    } else {
                        before.clone()
                    };
                    expected.exit = state.exit;
                    assert_eq!(
                        architectural(state.clone()),
                        architectural(expected.clone()),
                        "set={set} offset={offset}"
                    );
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("set={set} offset={offset}: {other:?}"),
            }
        }
    }
}
