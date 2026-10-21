//! MSR 的受保护源先从 Frame 装入；前导阶段不能提前改变 guest DIT 或 PC。
use super::*;

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn register_msr_recovers_before_preload_at_commit_and_after_commit() {
    require_dit();
    let _restore = host::RestoreDit::capture();
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    for register in [0, 16, 17, 18, 27, 28, 31] {
        for initial in [false, true] {
            let mut before = input(initial, OPAQUE[0]);
            let written = if register == 31 || initial { 0 } else { DIT };
            if register < 31 {
                before.gpr[register as usize] = (0x8d34_67fa_a0c5_0291 & !DIT) | written;
            }
            let mut after = before.clone();
            after.pc = PC + 4;
            after.flags = (after.flags & !DIT) | written;
            let artifact = compile(&[0xd51b_42a0 | register]);
            let positions: Vec<_> = artifact
                .code()
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter_map(|(index, word)| {
                    (u32::from_le_bytes(*word) & !31 == 0xd51b_42a0).then_some(index * 4)
                })
                .collect();
            assert_eq!(positions.len(), 1);
            let commit = positions[0] + 4;
            if matches!(register, 16 | 17 | 18 | 27 | 28) {
                assert!(positions[0] > 0, "protected source needs its real preload");
            }
            let mut captured = 0;
            let mut unreachable = 0;
            for offset in (0..artifact.code().len()).step_by(4) {
                let code = arena.publish(Arc::new(artifact.with_trap(offset))).unwrap();
                let mut state = before.clone();
                let stop = unsafe { thread.run(&code, &mut state, 0) }.unwrap();
                record(
                    &format!("msr-source-{register}-{initial}-{offset:04}"),
                    code.artifact(),
                    &format!("commit={commit} stop={stop:?}\nframe={state:#?}"),
                );
                match stop {
                    Stop::Interrupted => {
                        panic!("unexpected control notice in unbound recovery test")
                    }
                    Stop::Fault(fault) => {
                        assert_eq!(fault.signal(), libc::SIGTRAP);
                        assert_eq!(fault.native_pc, Some(native_address(&code, offset)));
                        assert_frame(&state, if offset < commit { &before } else { &after });
                        captured += 1;
                    }
                    Stop::Boundary(kind) => {
                        assert_eq!(kind, ExitKind::Fallthrough);
                        assert_frame(&state, &after);
                        unreachable += 1;
                    }
                }
            }
            assert!(captured > 0);
            eprintln!(
                "DIT register MSR source={register} initial={initial}: captured={captured} unreachable={unreachable}"
            );
        }
    }
}
