//! 公共执行入口正常离场只合并实际 NZCV，保留全部不透明位。

use super::*;

#[test]
fn normal_a64_boundaries_preserve_opaque_pstate_and_merge_only_nzcv() {
    let mut thread = ExecutionThread::new().unwrap();
    for opaque in OPAQUE {
        for case in Case::all() {
            let code = executable(Isa::A64, &case.word.to_le_bytes());
            let mut state = input(opaque);
            let expected = case.after(&state);
            assert_eq!(
                unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                Stop::Boundary(case.kind),
                "{case:?}"
            );
            assert_frame(&state, &expected);
            assert_eq!(state.flags & !NZCV, opaque);
        }
    }
}
