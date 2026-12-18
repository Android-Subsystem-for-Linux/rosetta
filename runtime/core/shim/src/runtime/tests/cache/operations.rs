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
            let mut expected = completed(&state, &window, ExitKind::Fallthrough, 4);
            if kind == CacheOp::InvalidateInstruction {
                // IC 不退场；guest 地址暂存到完成它的 DSB 或下一次返回 Rust。
                expected.ic_count = 1;
                expected.ic_lines[0] = logical;
            }
            assert_eq!(
                unsafe { thread.run(&code, &mut state, window.base()) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, expected, "{kind:?} Xt={rt}");
            assert_eq!(contents(&window), original);
        }
    }
    eprintln!(
        "cache maintenance: 128 DBT/native cases, all GPR/SP/PSTATE/TLS/Q/FP and runtime frame fields checked"
    );
}

struct CpuPin(libc::cpu_set_t);

impl CpuPin {
    /// Pins the calling thread to one online CPU from its current affinity mask so native and
    /// translated `CTR_EL0` / `DCZID_EL0` reads cannot span heterogeneous big.LITTLE clusters.
    fn acquire() -> Self {
        // SAFETY: zeroed `cpu_set_t` is a valid empty mask; `sched_getaffinity`/`sched_setaffinity`
        // with pid 0 target the calling thread and receive the exact byte length of the mask.
        unsafe {
            let mut previous = std::mem::zeroed::<libc::cpu_set_t>();
            assert_eq!(
                libc::sched_getaffinity(0, size_of_val(&previous), &mut previous),
                0,
                "sched_getaffinity failed: {}",
                std::io::Error::last_os_error()
            );
            let limit = usize::try_from(libc::sysconf(libc::_SC_NPROCESSORS_CONF))
                .unwrap_or(0)
                .min(size_of::<libc::cpu_set_t>() * 8);
            for cpu in 0..limit {
                if !libc::CPU_ISSET(cpu, &previous) {
                    continue;
                }
                let mut single = std::mem::zeroed::<libc::cpu_set_t>();
                libc::CPU_SET(cpu, &mut single);
                if libc::sched_setaffinity(0, size_of_val(&single), &single) == 0 {
                    return Self(previous);
                }
            }
            panic!(
                "failed to pin current thread to any allowed CPU: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}

impl Drop for CpuPin {
    fn drop(&mut self) {
        // SAFETY: `self.0` was populated by `sched_getaffinity` for the current thread.
        unsafe {
            let _ = libc::sched_setaffinity(0, size_of_val(&self.0), &self.0);
        }
    }
}

#[test]
fn translated_cache_geometry_reads_match_native_values_in_every_rt() {
    native::require_support();
    let _pin = CpuPin::acquire();
    let window = window();
    let (ctr, dczid) = native::geometry();
    // Guest CTR_EL0 clears DIC (bit 29) so self-modifying code always emits IC IVAU.
    let guest_ctr = ctr & !(1 << 29);
    let mut thread = ExecutionThread::new().unwrap();
    for (word, value) in [(0xd53b_0020u32, guest_ctr), (0xd53b_00e0, dczid)] {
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
    eprintln!("cache geometry: 64 DBT/native MRS cases, CTR={guest_ctr:#x} DCZID={dczid:#x}");
}
