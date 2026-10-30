//! PUSHF/POPF 的完整 flags、权限掩码与精确栈提交。
use super::*;

fn finished(before: &Frame, length: usize, stack: u64) -> Frame {
    let mut after = before.clone();
    after.pc += length as u64;
    after.gpr[4] = stack;
    after
}

fn deferred_sub(before: &mut Frame) {
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
}

#[test]
fn pushf_exports_all_flags_and_materializes_at_the_cold_boundary() {
    for (bytes, width) in [(&[0x9c][..], 8), (&[0x66, 0x9c][..], 2)] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, bytes);
        let mut before = fixture.state(PC, STACK);
        before.flags = 0x0024_4fd7;
        fixture.write_bytes((STACK - 8) as usize, &[0xcc; 8]);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, finished(&before, bytes.len(), STACK - width));
        let memory = fixture.bytes();
        assert_eq!(
            &memory[(STACK - width) as usize..STACK as usize],
            &before.flags.to_le_bytes()[..width as usize]
        );

        let mut before = fixture.state(PC, STACK);
        before.flags = 0x202;
        deferred_sub(&mut before);
        let mut materialized = before.clone();
        materialized.materialize_flags().unwrap();
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, materialized);
        assert_eq!(actual.gpr[4], STACK);
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, finished(&materialized, bytes.len(), STACK - width));
        let memory = fixture.bytes();
        assert_eq!(
            &memory[(STACK - width) as usize..STACK as usize],
            &materialized.flags.to_le_bytes()[..width as usize]
        );
    }
}

#[test]
fn popf_uses_the_user_mode_mask_and_discards_deferred_arithmetic() {
    for (bytes, width, old, popped, flags) in [
        (&[0x9d][..], 8, 0x202, u64::MAX, 0x0024_4fd7),
        (
            &[0x9d][..],
            8,
            0x1234_5678_9abc_def0,
            0,
            0x1234_5678_9a98_9222,
        ),
        (&[0x66, 0x9d][..], 2, 0x0027_4fd7, 0, 0x0026_0202),
        (&[0x66, 0x9d][..], 2, 0x0027_4fd7, 0xffff, 0x0026_4fd7),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, bytes);
        fixture.write(STACK, popped);
        let mut before = fixture.state(PC, STACK);
        before.flags = old;
        deferred_sub(&mut before);
        let mut expected = finished(&before, bytes.len(), STACK + width);
        expected.flags = flags;
        expected.deferred = [0; 4];
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected);
    }
}

#[test]
fn flags_stack_faults_leave_the_guest_state_unchanged() {
    for (bytes, width, push) in [
        (&[0x9c][..], 8, true),
        (&[0x66, 0x9c][..], 2, true),
        (&[0x9d][..], 8, false),
        (&[0x66, 0x9d][..], 2, false),
    ] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, bytes);
        let mut before = fixture.state(PC, STACK);
        before.gpr[4] = if push {
            CAPACITY as u64 + width
        } else {
            CAPACITY as u64 - 1
        };
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("out-of-window flags stack access did not fault")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(actual, before);
    }
}

#[test]
fn every_popf_trap_recovers_the_old_or_new_complete_state() {
    let artifact = Fixture::artifact(PC, &[0x9d], target());
    for offset in (0..artifact.code().len()).step_by(4) {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write(STACK, u64::MAX);
        let mut before = fixture.state(PC, STACK);
        before.flags = 0x202;
        let mut after = finished(&before, 1, STACK + 8);
        after.flags = 0x0024_4fd7;
        let code = fixture.publish(artifact.with_trap(offset));
        let mut actual = before.clone();
        match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
                let committed = actual.pc == after.pc;
                let mut expected = if committed { after } else { before };
                expected.exit = actual.exit;
                assert_eq!(actual, expected, "offset={offset}");
            }
            Stop::Boundary(ExitKind::Fallthrough) => assert_eq!(actual, after),
            other => panic!("offset={offset}: {other:?}"),
        }
    }
}
