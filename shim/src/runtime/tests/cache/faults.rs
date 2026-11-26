use super::*;
use std::os::unix::process::ExitStatusExt;

#[test]
fn inaccessible_cache_addresses_match_native_faults_and_restore_guest_state() {
    if let Ok(case) = std::env::var("SHIM_CACHE_CHILD") {
        let case: usize = case.parse().unwrap();
        let window = window();
        let logical = (2 * window.page_size()) as u64;
        eprintln!(
            "native invalid cache {:?}, logical={logical:#x}",
            CASES[case].1
        );
        unsafe {
            native::operation(CASES[case].1, window.base() + logical);
            libc::_exit(73)
        }
    }
    native::require_support();
    let window = window();
    let logical = (2 * window.page_size()) as u64;
    let mut thread = ExecutionThread::new().unwrap();
    for (case, (word, kind)) in CASES.into_iter().enumerate() {
        let output = native::child(
            "runtime::tests::cache::faults::inaccessible_cache_addresses_match_native_faults_and_restore_guest_state",
            &case.to_string(),
        );
        let native_fault = output.status.signal();
        if kind == CacheOp::InvalidateInstruction {
            assert!(
                native_fault == Some(libc::SIGSEGV) || output.status.code() == Some(73),
                "native IC: {:?}",
                output.status
            );
        } else {
            assert_eq!(
                native_fault,
                Some(libc::SIGSEGV),
                "native {kind:?}: {:?}",
                output.status
            );
        }
        for rt in [0, 16, 17, 18, 27, 28, 30] {
            let code = executable(Isa::A64, &(word | rt).to_le_bytes());
            let mut state = input();
            state.gpr[rt as usize] = logical;
            let stop = unsafe { thread.run(&code, &mut state, window.base()) }.unwrap();
            if native_fault.is_some() {
                let Stop::Fault(fault) = stop else {
                    panic!("{kind:?} Xt={rt} expected native fault: {stop:?}")
                };
                assert_eq!(
                    (fault.signal(), fault.address(), state.pc),
                    (libc::SIGSEGV, logical, PC)
                );
                let recovery = code.decode_recovery().unwrap();
                let point = recovery
                    .state_points()
                    .iter()
                    .find(|point| point.memory)
                    .unwrap();
                assert_eq!(
                    fault.native_pc,
                    Some(
                        code.mapping.execute.as_ptr() as u64
                            + code.offset as u64
                            + u64::from(point.start)
                    )
                );
                let mut expected = input();
                expected.gpr[rt as usize] = logical;
                expected.window_base = window.base();
                assert_eq!(state, expected);
                let syndrome = fault
                    .syndrome
                    .expect("real A64 cache fault must include ESR");
                assert_eq!((syndrome >> 26) & 63, 0x24);
                assert_eq!((syndrome >> 8) & 1, u64::from(kind != CacheOp::Zero));
                eprintln!(
                    "cache fault {kind:?} Xt={rt} guest_pc={:#x} si_addr={:#x} code={} esr={syndrome:#x}",
                    state.pc,
                    fault.address(),
                    fault.code()
                );
            } else {
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                let mut expected = input();
                expected.gpr[rt as usize] = logical;
                let mut expected = completed(&expected, &window, ExitKind::Fallthrough, 4);
                expected.ic_count = 1;
                expected.ic_lines[0] = logical;
                assert_eq!(state, expected);
                eprintln!(
                    "IC IVAU Xt={rt}: native/DBT both accept non-readable address; implementation-defined result retained"
                );
            }
        }
    }
}

#[test]
fn privileged_ic_all_operations_match_native_sigill() {
    if let Ok(case) = std::env::var("SHIM_CACHE_CHILD") {
        unsafe {
            match case.as_str() {
                "iallu" => core::arch::asm!("ic iallu", options(nostack)),
                "ialluis" => core::arch::asm!("ic ialluis", options(nostack)),
                _ => panic!("invalid native IC-all reference"),
            }
            libc::_exit(73)
        }
    }
    let window = window();
    let mut thread = ExecutionThread::new().unwrap();
    for (name, word) in [("iallu", 0xd508_751fu32), ("ialluis", 0xd508_711f)] {
        let output = native::child(
            "runtime::tests::cache::faults::privileged_ic_all_operations_match_native_sigill",
            name,
        );
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGILL),
            "native {name}: {:?}",
            output.status
        );
        let code = executable(Isa::A64, &word.to_le_bytes());
        let mut state = input();
        let mut expected = state.clone();
        expected.window_base = window.base();
        expected.exit = ExitKind::UndefinedInstruction.encode(4);
        assert_eq!(
            unsafe { thread.run(&code, &mut state, window.base()) }.unwrap(),
            Stop::Fault(Fault::software(
                libc::SIGILL,
                linux_raw_sys::general::ILL_ILLOPC as i32,
                PC
            )),
        );
        assert_eq!(state, expected);
        eprintln!("IC {name}: native SIGILL matched by precise guest software fault");
    }
}
