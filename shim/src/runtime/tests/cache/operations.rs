use super::*;

#[test]
fn cache_maintenance_preserves_the_full_frame_for_every_address_register() {
    native::require_support();
    let window = window();
    initialize(&window);
    let original = contents(&window);
    let mut thread = ExecutionThread::new().unwrap();
    for (word, kind) in CASES.into_iter().filter(|(_, kind)| *kind != CacheOp::Zero) {
        for rt in 0..32u8 {
            let logical = if rt == 31 {
                0
            } else {
                window.page_size() as u64 + 63
            };
            unsafe { native::operation(kind, window.base() + logical) };
            let code = executable(Isa::A64, &(word | u32::from(rt)).to_le_bytes());
            let mut state = input();
            if rt != 31 {
                state.gpr[usize::from(rt)] = logical;
            }
            let exit = if kind == CacheOp::InvalidateInstruction {
                ExitKind::CacheInvalidate {
                    address: if rt == 31 {
                        crate::ir::Register::Zero
                    } else {
                        crate::ir::Register::Gpr(rt)
                    },
                }
            } else {
                ExitKind::Fallthrough
            };
            let expected = completed(&state, &window, exit, 4);
            assert_eq!(
                unsafe { thread.run(&code, &mut state, window.base()) }.unwrap(),
                Stop::Boundary(exit)
            );
            assert_eq!(state, expected, "{kind:?} Xt={rt}");
            assert_eq!(contents(&window), original);
        }
    }
    eprintln!(
        "cache maintenance: 128 DBT/native cases, all GPR/SP/PSTATE/TLS/Q/FP and runtime frame fields checked"
    );
}

#[test]
fn translated_cache_geometry_reads_match_native_values_in_every_rt() {
    native::require_support();
    let window = window();
    let (ctr, dczid) = native::geometry();
    let mut thread = ExecutionThread::new().unwrap();
    for (word, value) in [(0xd53b_0020u32, ctr), (0xd53b_00e0, dczid)] {
        for rt in 0..32u8 {
            let code = executable(Isa::A64, &(word | u32::from(rt)).to_le_bytes());
            let mut state = input();
            let mut expected = completed(&state, &window, ExitKind::Fallthrough, 4);
            if rt != 31 {
                expected.gpr[usize::from(rt)] = value;
            }
            assert_eq!(
                unsafe { thread.run(&code, &mut state, window.base()) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, expected, "MRS {word:08x} Xt={rt}");
        }
    }
    eprintln!("cache geometry: 64 DBT/native MRS cases, CTR={ctr:#x} DCZID={dczid:#x}");
}
