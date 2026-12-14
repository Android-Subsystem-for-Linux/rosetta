use super::*;

#[test]
fn public_executor_runs_cross_source_context_pauses_infinite_code_and_joins() {
    if Fixture::child(
        "workloads::public_executor_runs_cross_source_context_pauses_infinite_code_and_joins",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let input = Fixture::frame(FIRST);
    let mut expected = input.clone();
    expected.gpr[0] = input.gpr[0] + 7;
    expected.gpr[1] = expected.gpr[0] + 9;
    expected.gpr[2] = input.tls[0];
    expected.pc = SECOND + 12;
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(
        fixture.read_frame(),
        expected,
        "complete A64 GP/SP/PC/NZCV/TLS/Q/FP control state"
    );
    eprintln!(
        "Hosted: procfs FD handoff and FilesUpdated; pre/post-Ready real syscall maps; single-RPC CreateThread; FIRST B->SECOND MRS/SVC complete Frame"
    );

    assert_eq!(
        fixture.request(libc::SYS_mprotect, [FIRST, PAGE, RX as u64, 0, 0, 0]),
        0
    );
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    assert_eq!(fixture.read_frame(), expected);
    // 同一 PC 从原八字节短块改为十二字节，不能沿用旧源码长度。
    fixture
        .memory
        .words(CODE_FILE, &[0x9100_0400, 0x9100_0821, 0xd400_0001]);
    // 宿主侧改写不经过 guest IC；按约定由映射编辑通知代码变化。
    assert_eq!(
        fixture.request(libc::SYS_mprotect, [FIRST, PAGE, RX as u64, 0, 0, 0]),
        0
    );
    let mut grown = input.clone();
    grown.gpr[0] += 1;
    grown.gpr[1] += 2;
    grown.pc = FIRST + 12;
    for _ in 0..2 {
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            DOORBELL_DONE_SYSCALL_DETACHED
        );
        assert_eq!(fixture.read_frame(), grown);
        assert_eq!(
            fixture.request(libc::SYS_mprotect, [FIRST, PAGE, RX as u64, 0, 0, 0]),
            0
        );
    }
    eprintln!(
        "Hosted: unchanged mprotect and same-PC grown source retain correct code reuse; actual publications captured"
    );

    let mut looping = Fixture::frame(LOOP);
    looping.gpr[0] = DATA;
    looping.gpr[1] = 1;
    fixture.enqueue(&looping, false);
    fixture.loop_started(1);
    // mmap 必须先让真正的 B.self 归还执行许可，再替换其取码页。
    // 恢复 PC 是 LOOP+4；若错误地重跑块首，replacement ADD 会污染 x3。
    fixture.map(LOOP, PAGE, RX, 11, 3 * PAGE, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        DOORBELL_DONE_SYSCALL_DETACHED
    );
    let mut resumed = looping.clone();
    resumed.pc = LOOP + 8;
    assert_eq!(
        fixture.read_frame(),
        resumed,
        "mapping pause resumes the recovered PC without repeating the replacement prefix"
    );
    assert_eq!(fixture.extra.wide(2 * PAGE).load(Ordering::Acquire), 1);
    eprintln!(
        "Hosted: real infinite B.self paused by mmap; actual mapping changed; recovered PC enters replacement SVC"
    );

    fixture.map(LOOP, PAGE, RX, 11, PAGE, false);
    looping.gpr[1] = 2;
    fixture.enqueue(&looping, false);
    fixture.loop_started(2);
    fixture.executor.close().unwrap();
    assert_eq!(
        fixture
            .tc_word(CONTEXT_SLOT_DOORBELL_OFFSET)
            .load(Ordering::Acquire)
            & DOORBELL_STATE_MASK,
        DOORBELL_UNEXPECTED_DEATH
    );
    assert_eq!(
        fixture.read_frame(),
        looping,
        "close does not export a partially executing Frame as a successful event"
    );
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    eprintln!(
        "Hosted: close interrupted the actual native loop; all native/service threads joined; executor mappings/FDs released"
    );
    Fixture::complete();
}
