//! Executable 的唯一构造口校验实际宿主，未发布的产物不能进入执行热路径。
use super::*;
use crate::target::{A64Features, Target};

#[test]
fn artifact_conditions_survive_publication_sharing_and_trap_derivation() {
    let mut arena = Arena::new(65536).unwrap();
    let host_dit = unsafe { libc::getauxval(libc::AT_HWCAP) } & libc::HWCAP_DIT != 0;
    for native_dit in [false, true] {
        let target = Target::new(
            A64Features::new(native_dit, false),
            A64Features::new(false, false),
        )
        .unwrap();
        let artifact = Arc::new(
            Compiler::compile(
                Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap(),
                target,
            )
            .unwrap(),
        );
        assert_eq!(artifact.with_trap(0).target(), target);
        let remaining = arena.remaining();
        let result = arena.publish(Arc::clone(&artifact));
        drop(artifact);
        if native_dit && !host_dit {
            assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Unsupported);
            assert_eq!(arena.remaining(), remaining);
        } else {
            let shared = Arc::new(result.unwrap());
            assert_eq!(Arc::clone(&shared).artifact().target(), target);
        }
    }
}

#[test]
fn actual_host_requirements_are_checked_before_executable_publication_and_arena_use() {
    let native_dit = unsafe { libc::getauxval(libc::AT_HWCAP) } & libc::HWCAP_DIT != 0;
    let required = Target::new(
        A64Features::new(true, false),
        A64Features::new(false, false),
    )
    .unwrap();
    let source = Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap();
    let artifact = Arc::new(Compiler::compile(source.clone(), required).unwrap());
    let mut arena = Arena::new(65536).unwrap();
    let remaining = arena.remaining();
    let result = arena.publish(Arc::clone(&artifact));
    if native_dit {
        assert_eq!(result.unwrap().artifact().target(), required);
    } else {
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Unsupported);
        assert_eq!(arena.remaining(), remaining);
    }
    assert_eq!(artifact.target(), required);
    // 同一个 Arena 仍能发布显式无扩展目标，不改写失败产物的条件。
    let ordinary = arena
        .publish(Arc::new(Compiler::compile(source, target()).unwrap()))
        .unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut state = frame(Isa::A64);
    state.flags = 0x9d63_b58a_95c3_6a91;
    let mut expected = state.clone();
    expected.pc = 0x1004;
    assert_eq!(
        unsafe { thread.run(&ordinary, &mut state, 0) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, expected);
    eprintln!("system HWCAP dit={native_dit}; compatibility checked before publication");
}

#[test]
fn actual_lse_requirement_is_checked_once_before_arena_publication() {
    let required =
        Target::new(A64Features::new(false, true), A64Features::new(false, true)).unwrap();
    let source = Source::new(Isa::A64, 0x1000, 0xc8a0_7c41u32.to_le_bytes().as_slice()).unwrap();
    let artifact = Arc::new(Compiler::compile(source, required).unwrap());
    let mut arena = Arena::new(65536).unwrap();
    let remaining = arena.remaining();
    let result = arena.publish(Arc::clone(&artifact));
    let supported = unsafe { libc::getauxval(libc::AT_HWCAP) } & libc::HWCAP_ATOMICS != 0;
    if supported {
        assert_eq!(result.unwrap().artifact().target(), required);
        assert!(arena.remaining() < remaining);
    } else {
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Unsupported);
        assert_eq!(arena.remaining(), remaining);
    }
    assert_eq!(artifact.target(), required);
}
