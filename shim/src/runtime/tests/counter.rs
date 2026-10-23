//! 真实计数域与完整现场；动态 CNTVCT 使用原生前后读数夹取，不伪造固定值。
use super::*;

fn ticks() -> u64 {
    let ticks;
    unsafe {
        core::arch::asm!(
            "isb", "mrs {ticks}, cntvct_el0", "isb",
            ticks = out(reg) ticks,
            options(nostack, preserves_flags)
        );
    }
    ticks
}

#[test]
fn frequency_and_virtual_count_keep_all_other_state_in_every_rt() {
    let frequency: u64;
    unsafe {
        core::arch::asm!("mrs {value}, cntfrq_el0", value=out(reg) frequency,
            options(nomem, nostack, preserves_flags));
    }
    assert!(frequency > 0);
    let mut thread = ExecutionThread::new().unwrap();
    for base in [0xd53b_e000u32, 0xd53b_e040] {
        for rt in 0..32usize {
            let code = executable(Isa::A64, &(base | rt as u32).to_le_bytes());
            let mut state = frame(Isa::A64);
            state.pc = 0x1000;
            state.flags = 0x95c3_6a91;
            state.fpcr = 0x0040_0000;
            state.fpsr = 0x0800_0000;
            let mut expected = state.clone();
            expected.pc += 4;
            expected.window_base = 0;
            expected.exit = ExitKind::Fallthrough.encode(0);
            let before = ticks();
            assert_eq!(
                unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            let after = ticks();
            if rt != 31 {
                let value = state.gpr[rt];
                if base == 0xd53b_e000 {
                    assert_eq!(value, frequency);
                } else {
                    assert!(
                        before <= value && value <= after,
                        "counter Rt={rt}: {before} <= {value} <= {after}"
                    );
                }
                expected.gpr[rt] = value;
            }
            assert_eq!(state, expected, "MRS {base:08x} Rt={rt}");
        }
    }
    eprintln!("counter: 64 native/DBT cases, CNTFRQ={frequency}, exact full Frame");
}
