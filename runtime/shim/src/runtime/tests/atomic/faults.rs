//! 真实权限/空洞/EOF/对齐故障与独立原生指令比较，Rs 不得提前提交。
mod native;
mod window;
use super::*;
use window::Window;

#[test]
#[ignore = "requires real HWCAP_ATOMICS; run the CAS device suite explicitly"]
fn atomic_faults_match_native_and_preserve_complete_original_frame() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    for kind in 0..4 {
        for size in 0..4 {
            if kind == 3 && size == 0 {
                continue;
            }
            for matches in [false, true] {
                let mask = u64::MAX >> (64 - (8 << size));
                let old = Window::value() & mask;
                let expected = (old ^ u64::from(!matches)) | (INITIAL & !mask);
                let reference = native::reference(kind, size, expected);
                for (rs, rt, rn) in [
                    (0, 1, 2),
                    (16, 17, 28),
                    (17, 16, 18),
                    (18, 27, 16),
                    (27, 28, 17),
                    (28, 18, 27),
                    (16, 17, 31),
                ] {
                    if kind == 3 && rn == 31 {
                        continue;
                    } // SP alignment has its own architectural fault.
                    let mut window = Window::new(kind);
                    let case = Case {
                        size,
                        acquire: true,
                        release: true,
                        expected: rs,
                        desired: rt,
                        base: rn,
                    };
                    let mut state = case.input();
                    state.gpr[rs as usize] = expected;
                    state.gpr[rt as usize] = DESIRED;
                    case.set_base(&mut state, window.offset());
                    let before = state.clone();
                    let artifact = Fixture::artifact(&[case.word()]);
                    let access = artifact
                        .state_points()
                        .iter()
                        .find(|point| point.memory)
                        .unwrap()
                        .start as u64;
                    let code = fixture.publish(artifact);
                    window.arm();
                    let stop =
                        unsafe { fixture.thread.run(&code, &mut state, window.base()) }.unwrap();
                    if reference[0] == 0 {
                        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                        let mut expected_state = case.after(&before, reference[3]);
                        expected_state.window_base = window.base();
                        assert_eq!(
                            state, expected_state,
                            "native completed: {case:?} kind={kind}"
                        );
                        continue;
                    }
                    let Stop::Fault(fault) = stop else {
                        panic!("CAS fault suppressed: {case:?} kind={kind} {stop:?}");
                    };
                    assert_eq!(
                        [fault.signal() as u64, fault.code() as u64, fault.address()],
                        reference[..3],
                        "{case:?} kind={kind} match={matches}"
                    );
                    assert_eq!(reference[3], expected, "native abort changed Rs");
                    let mut expected_state = before;
                    expected_state.window_base = window.base();
                    assert_eq!(
                        state, expected_state,
                        "{case:?} kind={kind} match={matches}"
                    );
                    assert_eq!(
                        fault.native_pc,
                        Some(code.mapping.execute.as_ptr() as u64 + code.offset as u64 + access)
                    );
                    if reference[6] != 0 {
                        assert_eq!(
                            fault.syndrome.map(|syndrome| syndrome & 0x7f),
                            Some(reference[5] & 0x7f),
                            "native WnR/DFSC: {case:?}"
                        );
                    }
                    assert!(window.prefix().iter().all(|byte| *byte == 0x87));
                }
            }
        }
    }
}

#[test]
#[ignore = "requires real HWCAP_ATOMICS; run the CAS device suite explicitly"]
fn cas_using_misaligned_logical_sp_reports_the_original_sp_before_access() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    for size in 0..4 {
        let case = Case {
            size,
            acquire: true,
            release: true,
            expected: 16,
            desired: 17,
            base: 31,
        };
        let code = fixture.publish(Fixture::artifact(&[case.word()]));
        let mut state = case.input();
        state.sp = OFFSET + 1;
        let before = state.clone();
        fixture.reset(INITIAL);
        let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
            panic!("SP check was omitted");
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGBUS, libc::BUS_ADRALN, OFFSET + 1)
        );
        let mut expected = before;
        expected.window_base = fixture.window.base();
        expected.exit = ExitKind::StackAlignment.encode(4);
        assert_eq!(state, expected);
        assert_eq!(
            Fixture::bytes(&fixture.window),
            Fixture::bytes(&fixture.reference)
        );
    }
}
