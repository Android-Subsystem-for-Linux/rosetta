//! 虚拟 CPU 未提供 DIT 时在原 guest PC 报异常，不执行宿主 DIT 指令。
use super::*;

fn words() -> impl Iterator<Item = u32> {
    (0..32)
        .flat_map(|rt| [0xd53b_42a0 | rt, 0xd51b_42a0 | rt])
        .chain((0..16).map(|imm| 0xd503_405f | (imm << 8)))
}

fn assert_architecture(actual: &Frame, expected: &Frame) {
    assert_eq!(actual.gpr, expected.gpr);
    assert_eq!(actual.sp, expected.sp);
    assert_eq!(actual.pc, expected.pc);
    assert_eq!(actual.flags, expected.flags);
    assert_eq!(actual.q, expected.q);
    assert_eq!(actual.tls, expected.tls);
    assert_eq!((actual.fpcr, actual.fpsr), (expected.fpcr, expected.fpsr));
}

#[test]
fn all_dit_accesses_without_the_guest_feature_return_precise_software_sigill() {
    let mut thread = ExecutionThread::new().unwrap();
    for word in words() {
        let code = executable(Isa::A64, &word.to_le_bytes());
        for dit in [0, Frame::DIT_MASK] {
            let mut state = frame(Isa::A64);
            state.flags = 0x9d63_b58a_94c3_6a91 | dit;
            state.pc = 0x1000;
            let before = state.clone();
            assert_eq!(
                unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                Stop::Fault(Fault {
                    signal: libc::SIGILL,
                    code: linux_raw_sys::general::ILL_ILLOPC as i32,
                    address: 0x1000,
                    native_pc: None,
                    syndrome: None,
                })
            );
            assert_architecture(&state, &before);
        }
    }
}

#[test]
fn undefined_instruction_preserves_prior_results_and_does_not_execute_following_code() {
    let words = [0xb100_0400u32, 0xd53b_42a1, 0x9100_0421]; // adds; mrs DIT; add x1
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let code = executable(Isa::A64, &bytes);
    let mut state = frame(Isa::A64);
    state.gpr[0] = u64::MAX;
    state.flags = 0x9d63_b58a_95c3_6a91;
    let mut expected = state.clone();
    expected.gpr[0] = 0;
    expected.flags = (state.flags & !Frame::NZCV_MASK) | 0x6000_0000;
    expected.pc = 0x1004;
    let Stop::Fault(fault) =
        unsafe { ExecutionThread::new().unwrap().run(&code, &mut state, 0) }.unwrap()
    else {
        panic!("expected guest undefined instruction")
    };
    assert_eq!((fault.signal, fault.address), (libc::SIGILL, 0x1004));
    assert_eq!((fault.native_pc, fault.syndrome), (None, None));
    assert_architecture(&state, &expected);
}

#[test]
fn internal_branch_can_skip_a_dit_instruction_missing_from_the_guest_cpu() {
    let words = [0x1400_0002u32, 0xd53b_42a0, 0x9100_0400];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let code = executable(Isa::A64, &bytes);
    let mut state = frame(Isa::A64);
    let mut expected = state.clone();
    expected.gpr[0] = expected.gpr[0].wrapping_add(1);
    expected.pc = 0x100c;
    assert_eq!(
        unsafe { run(&code, &mut state, 0) }.unwrap(),
        ExitKind::Fallthrough
    );
    assert_architecture(&state, &expected);
}

#[test]
fn every_reachable_word_in_the_undefined_exit_recovers_the_original_guest_pc() {
    let code = executable(Isa::A64, &0xd503_4f5fu32.to_le_bytes());
    let mut arena = Arena::new(65536).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut captured = 0;
    let mut unreachable = 0;
    for offset in (0..code.artifact().code().len()).step_by(4) {
        let artifact = code.artifact().with_trap(offset);
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let stem = std::path::Path::new(&directory).join(format!("undefined-{offset:04}"));
            std::fs::write(stem.with_extension("code"), artifact.code()).unwrap();
            std::fs::write(stem.with_extension("source"), artifact.source().bytes()).unwrap();
            std::fs::write(
                stem.with_extension("points"),
                format!("{:#?}\n{:#?}", artifact.state_points(), artifact.layouts()),
            )
            .unwrap();
        }
        let instrumented = arena.publish(Arc::new(artifact)).unwrap();
        let mut state = frame(Isa::A64);
        state.flags = 0x9d63_b58a_95c3_6a91;
        let mut expected = state.clone();
        expected.pc = 0x1000;
        let Stop::Fault(fault) = unsafe { thread.run(&instrumented, &mut state, 0) }.unwrap()
        else {
            panic!("undefined exit cannot fall through")
        };
        assert_architecture(&state, &expected);
        if fault.signal == libc::SIGTRAP {
            assert_eq!(
                fault.native_pc,
                Some(
                    instrumented.mapping.execute.as_ptr() as u64
                        + instrumented.offset as u64
                        + offset as u64
                )
            );
            captured += 1;
        } else {
            assert_eq!(fault.signal, libc::SIGILL);
            assert_eq!((fault.native_pc, fault.syndrome), (None, None));
            unreachable += 1;
        }
    }
    assert!(captured > 0);
    eprintln!("undefined exit recovery captured={captured} unreachable={unreachable}");
}
