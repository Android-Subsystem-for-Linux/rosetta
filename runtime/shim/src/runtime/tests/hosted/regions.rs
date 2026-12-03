//! 公开执行器的普通控制流、源码依赖和合流后真实 SP 故障。
use super::*;

#[test]
fn ordinary_loop_keeps_complete_state_after_literal_and_instruction_changes() {
    if Fixture::child(
        "regions::ordinary_loop_keeps_complete_state_after_literal_and_instruction_changes",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    fixture.memory.words(
        CODE_FILE,
        &[
            0x1400_0004, // B test at +16.
            0x9100_0c42, // ADD x2,x2,#3.
            0x1400_0002, // B test; skip actual literal at +12.
            0xffff_ffff,
            0xf100_0400, // SUBS x0,x0,#1.
            0x54ff_ff81, // B.NE body at +4.
            0xd400_0001,
        ],
    );
    for (round, (entry, count)) in [(0, 1), (16, 2), (16, 257), (16, 4097)]
        .into_iter()
        .enumerate()
    {
        // A literal mutation is not a code mutation. Change an actual emitted
        // instruction last, so the same entry must observe its new semantics.
        fixture.memory.write(CODE_FILE + 12, round as u32);
        let step = if round == 3 {
            fixture.memory.words(CODE_FILE + 4, &[0x9100_1442]); // ADD x2,#5.
            // 宿主侧改写不经过 guest IC；按约定由映射编辑通知代码变化。
            assert_eq!(
                fixture.request(libc::SYS_mprotect, [FIRST, PAGE, RX as u64, 0, 0, 0]),
                0
            );
            5
        } else {
            3
        };
        // 后三轮直接从 test 入场：body 早于真实入口，仍须参与同一区域，
        // 并在其指令改变时失效；跳过的 literal 不成为源码依赖。
        let mut input = Fixture::frame(FIRST + entry);
        input.gpr[0] = count;
        let mut expected = input.clone();
        expected.gpr[0] = 0;
        expected.gpr[2] += (count - 1) * step;
        expected.flags = (expected.flags & !Frame::NZCV_MASK) | 0x6000_0000;
        expected.pc = FIRST + 28;
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(
            fixture.read_frame(),
            expected,
            "ordinary loop round {round}"
        );
    }
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}

#[test]
fn conditional_stack_join_checks_the_executed_path_at_the_true_load_pc() {
    if Fixture::child(
        "regions::conditional_stack_join_checks_the_executed_path_at_the_true_load_pc",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    fixture.memory.words(
        CODE_FILE,
        &[
            0xb400_0060, // CBZ x0,load at +12.
            0x9100_07ff, // ADD SP,SP,#1.
            0x1400_0001, // B load.
            0xf940_03e2, // LDR x2,[SP].
            0xd400_0001,
        ],
    );
    let value = 0x67fe_4321_983a_b5d0u64;
    fixture.extra.write(2 * PAGE, value);
    // Repeat the good path after the fault: neither a linear alignment proof
    // nor the preceding context's SP may leak across the internal join.
    for misaligned in [false, true, false] {
        let mut input = Fixture::frame(FIRST);
        input.gpr[0] = u64::from(misaligned);
        input.sp = DATA;
        let mut expected = input.clone();
        fixture.enqueue(&input, false);
        if misaligned {
            expected.sp += 1;
            expected.pc = FIRST + 12;
            assert_eq!(
                fixture.completed(Duration::from_secs(3)),
                SYSMSG__CONTEXT_STATE_FAULT
            );
            assert_eq!(
                fixture.tc_read::<i64>(THREAD_CONTEXT_SIGNO_OFFSET),
                i64::from(libc::SIGBUS)
            );
            assert_eq!(
                fixture.tc_read::<i32>(THREAD_CONTEXT_SIGNAL_INFO__CODE_OFFSET),
                libc::BUS_ADRALN
            );
        } else {
            expected.gpr[2] = value;
            expected.pc = FIRST + 20;
            assert_eq!(
                fixture.completed(Duration::from_secs(3)),
                SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
            );
        }
        assert_eq!(
            fixture.read_frame(),
            expected,
            "SP join misaligned={misaligned}"
        );
    }
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
