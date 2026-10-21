//! PC 相对载入与非故障 Prefetch 的独立验证。

use super::*;
use crate::runtime::tests::target;

#[test]
fn literal_and_prefetch_use_logical_pc_without_data_register_effects() {
    let mut harness = Harness::new("literal-prefetch");
    let mut memory = memory::<8192>();
    for opc in 0..4 {
        for offset in [-256, -4, 0, 4, 252] {
            for rt in BANK {
                let mut frame = initial();
                let mut expected = frame.clone();
                expected.pc = PC + 4;
                let word =
                    0x1800_0000 | (opc << 30) | ((((offset / 4) as u32) & 0x7ffff) << 5) | rt;
                if opc != 3 && rt != 31 {
                    expected.gpr[rt as usize] = loaded(
                        &memory[(PC as i64 + i64::from(offset)) as usize..],
                        if opc == 1 { 3 } else { 2 },
                        if opc == 2 { 2 } else { 1 },
                    );
                }
                assert_eq!(
                    harness.execute(word, &mut frame, &mut memory),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                architectural_eq(&frame, &expected);
            }
        }
    }
    for word in [0xf980_0020u32, 0xf89f_f020, 0xf8a2_d820, 0xf980_03ff] {
        let mut frame = initial();
        frame.gpr[1] = 512;
        frame.gpr[2] = u64::MAX - 2;
        let mut expected = frame.clone();
        expected.pc = PC + 4;
        assert_eq!(
            harness.execute(word, &mut frame, &mut memory),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        architectural_eq(&frame, &expected);
    }
    for offset in 0..16 {
        for word in [0xf980_03e0, 0xf89f_f3e0, 0xf8a2_7be0] {
            let mut frame = initial();
            frame.sp += offset;
            frame.gpr[2] = 0;
            let mut expected = frame.clone();
            expected.pc = PC + 4;
            assert_eq!(
                harness.execute(word, &mut frame, &mut memory),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            architectural_eq(&frame, &expected);
        }
    }
}

#[test]
fn prefetch_does_not_prove_sp_alignment_for_a_later_data_access() {
    for hint in [0xf980_03e0u32, 0xf89f_f3e0, 0xf8a2_7be0] {
        let bytes: Vec<_> = [hint, 0xf940_03e0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let artifact =
            Compiler::compile(Source::new(Isa::A64, PC, bytes).unwrap(), target()).unwrap();
        let mut arena = Arena::new(65536).unwrap();
        let code = arena.publish(Arc::new(artifact)).unwrap();
        let mut thread = ExecutionThread::new().unwrap();
        let mut memory = memory::<2048>();
        let mut state = initial();
        state.sp = 513;
        state.gpr[2] = 0;
        let mut expected = state.clone();
        expected.pc = PC + 4;
        let Stop::Fault(fault) =
            unsafe { thread.run(&code, &mut state, memory.as_mut_ptr() as u64) }.unwrap()
        else {
            panic!("data access after prefetch must check SP")
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGBUS, libc::BUS_ADRALN, 513)
        );
        architectural_eq(&state, &expected);
    }
}

core::arch::global_asm!(
    ".text",
    ".global shim_test_native_prefetch_sp",
    ".hidden shim_test_native_prefetch_sp",
    ".type shim_test_native_prefetch_sp,%function",
    "shim_test_native_prefetch_sp:",
    "mov x9,sp",
    "mov sp,x0",
    "cbz x1,2f",
    "cmp x1,#1",
    "b.ne 3f",
    "prfum pldl1keep,[sp,#-1]",
    "b 4f",
    "2: prfm pldl1keep,[sp]",
    "b 4f",
    "3: mov x1,#0",
    "prfm pldl1keep,[sp,x1,lsl #3]",
    "4: mov sp,x9",
    "ret",
    ".size shim_test_native_prefetch_sp,.-shim_test_native_prefetch_sp",
);

#[test]
fn native_prefetch_child() {
    if std::env::var_os("SHIM_NATIVE_PREFETCH_CHILD").is_none() {
        return;
    }
    unsafe extern "C" {
        fn shim_test_native_prefetch_sp(stack: u64, mode: u64);
    }
    let mut memory = vec![0u8; 65536];
    let base = (memory.as_mut_ptr() as u64 + 32768 + 15) & !15;
    for mode in 0..3 {
        for offset in 0..16 {
            unsafe { shim_test_native_prefetch_sp(base + offset, mode) };
        }
    }
    println!("native PRFM/PRFUM: 3 forms x 16 SP offsets completed without fault");
}

#[test]
fn native_prefetch_accepts_unaligned_sp() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "runtime::tests::memory::prefetch::native_prefetch_child",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("SHIM_NATIVE_PREFETCH_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?} {} {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    print!("{}", String::from_utf8_lossy(&output.stdout));
}
