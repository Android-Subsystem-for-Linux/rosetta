//! 旧 Host callback 内同步嵌套控制通知：pipe 已空仍必须在回 guest 前读 sticky。
mod fixture;
mod probe;
mod sender;

use super::{ExecutionThread, ExitKind, Isa, Stop, executable, frame};
use fixture::Fixture;
use probe::Probe;
use sender::Sender;
use std::{
    io, thread,
    time::{Duration, Instant},
};

#[test]
fn nested_notice_drained_inside_the_old_handler_still_interrupts_guest_reentry() {
    if Fixture::child("nested_notice_drained_inside_the_old_handler_still_interrupts_guest_reentry")
    {
        return;
    }
    let mut fixture = Fixture::new();
    let forever = executable(Isa::A64, &0x1400_0000u32.to_le_bytes()); // b .
    let finite = executable(Isa::A64, &0xd503_201fu32.to_le_bytes()); // nop
    assert_eq!(
        &forever.artifact().code()[..4],
        &0x1400_0000u32.to_le_bytes()
    );
    let entry = forever.mapping.execute.as_ptr() as u64 + forever.offset as u64;
    {
        let mut current = ExecutionThread::new().unwrap();
        fixture.bind(&mut current);
        assert!(!current.acknowledge_interrupt().unwrap());
        Probe::entry(entry);
        let mut state = frame(Isa::A64);
        state.pc = 0x1000;
        state.flags = 0x2468_ace0_95a3_6c17;
        let before = state.clone();
        let sender = Sender::start(unsafe { libc::pthread_self() });
        // 这份已逐字检查的代码只有B.self、不访存；Frame/Artifact/reader/writer
        // 全程稳定。控制通知是指定退出路径，缺陷导致不退出时由独立child
        // 15秒总期限终止，不把任意不终止输入作为产品正确性保证。
        let result = unsafe { current.run(&forever, &mut state, 0) };
        // 当前目标原生线程仍在本函数内：先停sender并实际join，再检查/退出。
        let sent = sender.stop();
        let observation = Probe::observe();
        eprintln!(
            "nested-control sent={sent} entry={entry:#x} result={result:?} observation={observation:?}"
        );
        assert!(sent > 0);
        assert_eq!(result.unwrap(), Stop::Interrupted);
        assert_eq!(
            state, before,
            "outer guest ucontext must restore the complete A64 Frame"
        );
        assert!(observation.hits > 0 && observation.completed > 0);
        assert!(
            observation.empty_after_write > 0,
            "nested SIGCHLD must drain before the old callback continues"
        );
        assert_eq!(observation.chld_blocked, 0);
        assert_eq!(observation.write_result, 1);
        assert_eq!(
            (
                observation.poll_result,
                observation.poll_events,
                observation.error
            ),
            (0, 0, 0)
        );
        assert_eq!(observation.pc, entry);
        assert!(current.acknowledge_interrupt().unwrap());
        assert!(!current.acknowledge_interrupt().unwrap());
        let mut next = before.clone();
        assert_eq!(
            unsafe { current.run(&finite, &mut next, 0) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(next.pc, 0x1004);
        assert_eq!(next.gpr, before.gpr);
        assert_eq!(next.q, before.q);
        assert_eq!(next.flags, before.flags);
        assert_eq!(next.tls, before.tls);
        assert_eq!(next.sp, before.sp);
    }
    drop(fixture);
    Fixture::complete();
}
