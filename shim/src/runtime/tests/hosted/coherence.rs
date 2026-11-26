use super::*;

#[test]
fn instruction_cache_boundary_reenters_changed_code_and_keeps_unchanged_sources() {
    if Fixture::child(
        "coherence::instruction_cache_boundary_reenters_changed_code_and_keeps_unchanged_sources",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let input = Fixture::frame(SECOND);
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
    );
    let mut primed = input.clone();
    primed.gpr[1] = input.gpr[0] + 9;
    primed.gpr[2] = input.tls[0];
    primed.pc = SECOND + 12;
    assert_eq!(fixture.read_frame(), primed);

    // 原产物已执行过。沿真实 guest 页修改指令，DC/IC 以 guest 地址
    // 操作真实投影；随后必须从修改后的第二块继续，而不是重跑维护前缀。
    const ALIAS: u64 = 0xb000;
    fixture.map(ALIAS, PAGE, RW, 11, 0, false);
    fixture.memory.words(
        CODE_FILE,
        &[
            0x9100_0400, // add x0,x0,#1
            0xb900_0211, // str w17,[x16] (RW alias of SECOND)
            0xd50b_7b30, // dc cvau,x16
            0xd503_3b9f, // dsb ish
            0xd50b_7530, // ic ivau,x16
            0xd503_3b9f, // dsb ish
            0xd503_3fdf, // isb
            0x1400_0ff9, // b SECOND (from FIRST+28)
        ],
    );
    let mut input = Fixture::frame(FIRST);
    input.gpr[16] = ALIAS;
    input.gpr[17] = 0x9100_0c21; // add x1,x1,#3
    let mut expected = input.clone();
    expected.gpr[0] += 1;
    expected.gpr[1] += 3;
    expected.gpr[2] = input.tls[0];
    expected.pc = SECOND + 12;
    for _ in 0..3 {
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(fixture.read_frame(), expected);
    }
    // 没有任何已编译 owner 的正常数据页同样可以执行 IC；不能把地址
    // 当作取指，或无条件清空全部代码。输入现场和已有产物仍须保留。
    input.gpr[16] = DATA;
    expected.gpr[16] = DATA;
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
    );
    assert_eq!(fixture.read_frame(), expected);
    eprintln!(
        "Hosted: guest RW/RX alias store and IC, repeated unchanged IC, ownerless data IC, DSB/ISB, cross-source branch and complete Frame"
    );
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}

#[test]
fn full_guest_unmap_flushes_code_and_allows_reusing_the_executor() {
    if Fixture::child("coherence::full_guest_unmap_flushes_code_and_allows_reusing_the_executor") {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let input = Fixture::frame(FIRST);
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
    );
    let mut primed = input.clone();
    primed.gpr[0] += 7;
    primed.gpr[1] = primed.gpr[0] + 9;
    primed.gpr[2] = input.tls[0];
    primed.pc = SECOND + 12;
    assert_eq!(fixture.read_frame(), primed);

    // 模拟上游 subprocess.Release() 归还空闲 executor 前的整窗 munmap(0, stubStart)。
    assert_eq!(fixture.request(libc::SYS_munmap, [0, STUB, 0, 0, 0, 0]), 0);

    // 同一 executor 复用：映射新代码并确认执行线程经 collect 唤醒后仍正常执行。
    fixture
        .extra
        .words(0, &[0x9100_0c01, 0xd53b_d042, 0xd400_0001]); // add x1,x0,#3; mrs x2,tpidr_el0; svc
    fixture.map(FIRST, PAGE, RX, 3, CODE_FILE, false);
    fixture.map(SECOND, PAGE, RX, 11, 0, false);
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
    );
    let mut reused = input.clone();
    reused.gpr[0] += 7;
    reused.gpr[1] = reused.gpr[0] + 3;
    reused.gpr[2] = input.tls[0];
    reused.pc = SECOND + 12;
    assert_eq!(fixture.read_frame(), reused);

    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
