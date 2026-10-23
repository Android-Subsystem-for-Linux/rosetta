use super::*;

#[test]
fn deferred_exclusive_fetch_faults_only_when_taken_then_promotes_after_mapping() {
    if Fixture::child(
        "exclusive::deferred_exclusive_fetch_faults_only_when_taken_then_promotes_after_mapping",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let entry = FIRST + PAGE - 16;
    let finish = 2 * PAGE;
    let target = 3 * PAGE;
    let branch =
        |from: u64, to: u64| 0x1400_0000 | (((to as i64 - from as i64) / 4) as u32 & 0x03ff_ffff);
    fixture.extra.words(PAGE, &[0xd400_0001]);
    fixture.map(finish, PAGE, RX, 11, PAGE, false);
    let retry = |from: u64, to: u64| {
        0x3500_0003 | (((((to as i64 - from as i64) / 4) as u32) & 0x7ffff) << 5)
    };
    let cbz = 0x3400_0001 | ((((target - (entry + 4)) / 4) as u32) << 5);
    fixture.memory.words(
        CODE_FILE + PAGE - 16,
        &[
            0xc85f_7c02, // ldxr x2,[x0]
            cbz,         // cbz w1,target (not mapped)
            0xc803_7c02, // stxr w3,x2,[x0]
            retry(entry + 12, entry),
        ],
    );
    fixture.extra.write(2 * PAGE, 0x37u64);
    let mut input = Fixture::frame(entry);
    input.gpr[0] = DATA;
    input.gpr[1] = 1;
    let mut expected = input.clone();
    expected.gpr[2] = 0x37;
    expected.gpr[3] = 0;
    expected.pc = finish + 4;
    for _ in 0..3 {
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(
            fixture.read_frame(),
            expected,
            "untaken missing edge must not pre-fault or prevent STXR success"
        );
    }
    input.gpr[1] = 0;
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_FAULT
    );
    let mut faulted = input.clone();
    faulted.gpr[2] = 0x37;
    faulted.pc = target;
    assert_eq!(
        fixture.read_frame(),
        faulted,
        "the real LDXR precedes the taken fetch fault"
    );
    assert_eq!(
        fixture.tc_read::<i64>(THREAD_CONTEXT_SIGNO_OFFSET),
        i64::from(libc::SIGSEGV)
    );
    fixture.extra.words(
        3 * PAGE,
        &[
            0xc803_7c02,
            retry(target + 4, entry),
            branch(target + 8, finish),
        ],
    );
    // 只提供真正的缺边目标；中间普通页不是新的代码依赖。
    fixture.map(target, PAGE, RX, 11, 3 * PAGE, false);
    expected.gpr[1] = 0;
    fixture.enqueue(&faulted, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
    );
    assert_eq!(
        fixture.read_frame(),
        expected,
        "resuming the real fault PC can fail STXR and retry the complete native region"
    );
    for _ in 0..2 {
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(
            fixture.read_frame(),
            expected,
            "newly readable dependency must promote the cached prefix to a complete native region"
        );
    }
    assert_eq!(fixture.extra.read::<u64>(2 * PAGE), 0x37);
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    eprintln!(
        "Hosted exclusive: untaken missing branch, precise taken fetch fault after LDXR, mapped dependency promotion and native STXR success"
    );
    Fixture::complete();
}
