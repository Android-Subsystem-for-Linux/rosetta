use super::*;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

static BUS_HANDLER: AtomicUsize = AtomicUsize::new(0);
static BUS_ADDRESS: AtomicU64 = AtomicU64::new(0);
static BUS_DELIVERIES: AtomicUsize = AtomicUsize::new(0);

struct NativeSignal {
    original: libc::sigaction,
}

impl NativeSignal {
    fn install() -> Self {
        // SAFETY: The isolated child owns the disposition and the query writes a sigaction.
        let mut original: libc::sigaction = unsafe { core::mem::zeroed() };
        // SAFETY: Query only; original is live writable storage.
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGBUS, std::ptr::null(), &mut original) },
            0
        );
        assert_ne!(original.sa_flags & libc::SA_SIGINFO, 0);
        assert!(original.sa_sigaction > libc::SIG_IGN);
        BUS_HANDLER.store(original.sa_sigaction, Ordering::Relaxed);
        let mut action = original;
        action.sa_sigaction = Self::capture as *const () as usize;
        // SAFETY: The live callback uses the same signal flags, mask and stack as shim.
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGBUS, &action, std::ptr::null_mut()) },
            0
        );
        Self { original }
    }

    fn address(&self) -> u64 {
        assert_eq!(BUS_DELIVERIES.swap(0, Ordering::Relaxed), 1);
        BUS_ADDRESS.load(Ordering::Relaxed)
    }

    unsafe extern "C" fn capture(
        signal: i32,
        info: *mut libc::siginfo_t,
        context: *mut libc::c_void,
    ) {
        // SAFETY: The kernel supplies the live siginfo for this signal delivery.
        BUS_ADDRESS.store(unsafe { (*info).si_addr() } as u64, Ordering::Relaxed);
        BUS_DELIVERIES.fetch_add(1, Ordering::Relaxed);
        type Handler = unsafe extern "C" fn(i32, *mut libc::siginfo_t, *mut libc::c_void);
        // SAFETY: install saved shim's registered SA_SIGINFO callback of exactly this type.
        let handler: Handler = unsafe { core::mem::transmute(BUS_HANDLER.load(Ordering::Relaxed)) };
        // SAFETY: Forward the original, unmodified kernel arguments to that callback.
        unsafe { handler(signal, info, context) };
    }
}

impl Drop for NativeSignal {
    fn drop(&mut self) {
        // SAFETY: original is the disposition saved before installing the test callback.
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGBUS, &self.original, std::ptr::null_mut()) },
            0
        );
    }
}

#[test]
fn a64_sp_memory_alignment_matches_native_without_changing_flags_or_storing_on_fault() {
    const CHILD: &str = "SHIM_SP_ALIGNMENT_SIGNAL_CHILD";
    const CHECKED: i32 = 73;
    if std::env::var_os(CHILD).is_none() {
        let output = child_test(
            module_path!(),
            "a64_sp_memory_alignment_matches_native_without_changing_flags_or_storing_on_fault",
        )
        .env(CHILD, "1")
        .output()
        .unwrap();
        assert_eq!(
            output.status.code(),
            Some(CHECKED),
            "SP alignment child {:?}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    check_stack_faults();
    std::process::exit(CHECKED);
}

fn check_stack_faults() {
    let mut thread = ExecutionThread::new().unwrap();
    let native = NativeSignal::install();
    for (word, stores) in [
        (0xf940_03e0u32, false),
        (0xf900_03e0, true),
        (0xf940_07e0, false),
    ] {
        let code = executable(Isa::A64, &word.to_le_bytes());
        for offset in 0..16 {
            let mut memory = Bytes([0x5a; 128]);
            let base = memory.0.as_mut_ptr() as u64;
            let mut state = frame(Isa::A64);
            state.sp = offset;
            state.flags = 0x9000_0000;
            let before = state.clone();
            // SAFETY: The aligned, exclusive fixture covers all tested stack operands.
            let stop = unsafe { thread.run(&code, &mut state, base) }.unwrap();
            assert_eq!(state.flags, before.flags);
            assert_eq!(state.sp, before.sp);
            assert_eq!(state.q, before.q);
            assert_eq!(state.tls, before.tls);
            if offset == 0 {
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                assert_eq!(state.pc, 0x1004);
                if stores {
                    assert_eq!(&memory.0[..8], &before.gpr[0].to_le_bytes());
                } else {
                    assert_eq!(state.gpr[0], 0x5a5a_5a5a_5a5a_5a5a);
                }
            } else {
                let Stop::Fault(fault) = stop else {
                    panic!("unaligned SP must fault before access")
                };
                assert_eq!(fault.signal(), libc::SIGBUS);
                assert_eq!(fault.code(), libc::BUS_ADRALN);
                // Older kernels can report an unspecified address for this trap.
                assert_eq!(
                    base.wrapping_add(fault.address()),
                    native.address(),
                    "word {word:#010x}, SP {offset:#x}"
                );
                // The hardware SP (window base + SP) takes the real SP alignment fault.
                assert!(fault.native_pc.is_some());
                assert_eq!(state.pc, 0x1000);
                assert_eq!(state.gpr, before.gpr);
                assert_eq!(memory.0, [0x5a; 128]);
            }
        }
    }
}

#[test]
fn a64_sp_alignment_proof_rechecks_writes_and_branch_entries() {
    for (words, sp, x0, x1, expected_pc, expected_sp) in [
        (
            vec![0xf940_03e0, 0x9100_003f, 0xf900_03e2],
            0,
            0,
            8,
            0x1008,
            8,
        ),
        (
            vec![0xb500_0040, 0xf940_03e2, 0xf900_03e1],
            8,
            1,
            0x1234,
            0x1008,
            8,
        ),
        (
            vec![0xf940_03e0, 0x9100_07ff, 0xf900_03e2],
            0,
            0,
            0,
            0x1008,
            1,
        ),
        (
            vec![0xf940_03e0, 0x8b30_63ff, 0xf900_03e2],
            0,
            0,
            0,
            0x1008,
            1,
        ),
    ] {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = executable(Isa::A64, &bytes);
        let mut memory = Bytes([0x5au8; 128]);
        let mut state = frame(Isa::A64);
        state.sp = sp;
        state.gpr[0] = x0;
        state.gpr[1] = x1;
        state.gpr[16] = 1;
        state.flags = 0xa000_0000;
        let stop = unsafe {
            ExecutionThread::new()
                .unwrap()
                .run(&code, &mut state, memory.as_mut_ptr() as u64)
        }
        .unwrap();
        let Stop::Fault(fault) = stop else {
            panic!("expected SP alignment fault")
        };
        assert_eq!(fault.signal(), libc::SIGBUS);
        assert_eq!(fault.address(), expected_sp);
        assert_eq!(state.pc, expected_pc);
        assert_eq!(state.sp, expected_sp);
        assert_eq!(state.flags, 0xa000_0000);
        assert_eq!(&*memory, &[0x5a; 128]);
    }
    // 对齐只约束语义上的 SP。普通 GPR=8 以及暂时不齐后恢复 SP 都合法。
    for (words, sp, final_sp) in [
        (vec![0xf940_0020], 8, 8),
        (vec![0x9100_07ff, 0xd100_07ff, 0xf940_03e0], 0, 0),
        (vec![0xf940_03e0, 0x9100_43ff, 0xf940_03e2], 0, 16),
        (vec![0xf940_03e0, 0x1100_43ff, 0xf940_03e2], 0, 16),
    ] {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = executable(Isa::A64, &bytes);
        let mut memory = Bytes([0x5au8; 128]);
        let mut state = frame(Isa::A64);
        state.sp = sp;
        state.gpr[1] = 8;
        assert_eq!(
            unsafe { run(&code, &mut state, memory.as_mut_ptr() as u64) }.unwrap(),
            ExitKind::Fallthrough
        );
        assert_eq!(state.gpr[0], 0x5a5a_5a5a_5a5a_5a5a);
        assert_eq!(state.sp, final_sp);
    }
}
