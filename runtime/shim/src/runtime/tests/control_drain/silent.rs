use super::read_fault::ReadFault;
use super::*;

#[test]
fn quiet_ack_skips_read_but_a_real_notice_preserves_the_actual_kernel_error() {
    if Fixture::child(
        "silent::quiet_ack_skips_read_but_a_real_notice_preserves_the_actual_kernel_error",
    ) {
        return;
    }
    let finite = executable(Isa::A64, &0xd503_201fu32.to_le_bytes()); // nop
    let (reader, writer, capacity) = Fixture::pipe(false);
    let raw = reader.as_raw_fd();
    let mut execution = ExecutionThread::new().unwrap();
    execution.bind_interrupt(reader).unwrap();
    assert!(!execution.acknowledge_interrupt().unwrap());
    ReadFault::install(raw); // 已用真实read验证本FD确实返回EIO。
    for _ in 0..4 {
        assert!(!execution.acknowledge_interrupt().unwrap());
    }
    let mut state = frame(Isa::A64);
    let before = state.clone();
    // 有限、已逐字检查的NOP；不访存，窗口0对齐，Artifact/Frame全程稳定。
    assert_eq!(
        unsafe { execution.run(&finite, &mut state, 0) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.pc, 0x1004);
    assert_eq!(state.gpr, before.gpr);
    assert_eq!(state.q, before.q);
    assert_eq!(state.flags, before.flags);
    assert_eq!(state.sp, before.sp);
    assert_eq!(state.tls, before.tls);
    Fixture::write(&writer, &[1]); // 同一真实owner线程，CHLD未屏蔽，handler读才得到EIO。
    // run不做ack/read；此处先失败，证明错误已由真实通知handler保存，
    // 不是后面的ack主动read才制造出来的错误。
    let notice_run_error = unsafe { execution.run(&finite, &mut state, 0) }.unwrap_err();
    assert_eq!(notice_run_error.raw_os_error(), Some(libc::EIO));
    let first = execution.acknowledge_interrupt().unwrap_err();
    assert_eq!(first.raw_os_error(), Some(libc::EIO));
    assert_eq!(
        execution
            .acknowledge_interrupt()
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EIO)
    );
    let run_error = unsafe { execution.run(&finite, &mut state, 0) }.unwrap_err();
    assert_eq!(run_error.raw_os_error(), Some(libc::EIO));
    eprintln!(
        "control-drain quiet reader={raw} capacity={capacity} targeted_read=EIO quiet_acks=4 finite_run=Fallthrough notice_run_error={notice_run_error} ack_error={first} subsequent_run_error={run_error}"
    );
    drop(execution);
    drop(writer);
    Fixture::complete();
}
