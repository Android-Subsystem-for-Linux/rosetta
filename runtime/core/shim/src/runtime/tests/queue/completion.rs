use super::*;

mod control;

#[test]
fn claim_and_completion_transfer_the_full_frame_across_distinct_aliases() {
    if Fixture::child(
        "completion::claim_and_completion_transfer_the_full_frame_across_distinct_aliases",
    ) {
        return;
    }
    let fixture = Fixture::new();
    {
        let queue = fixture.queue().unwrap();
        let peer = fixture.peer;
        let input = Fixture::frame(0x7891_2365_4112_abc0);
        let output = Fixture::frame(0x8194_3197_08a3_fff0);
        let tail = [0xa5u8; THREAD_CONTEXT_FP_STATE_SIZE - FP_BYTES];
        peer.seed(3, &input);
        peer.write(3, THREAD_CONTEXT_FP_STATE_OFFSET + FP_BYTES, tail);
        let index = peer.enqueue(3);
        let mut worker = fixture.thread(&queue, 1).unwrap();
        let stop = RunControl::default();
        let mut context = worker.wait(&stop).unwrap().unwrap();
        assert_eq!(context.id(), 3);
        assert_eq!(context.frame(), &input);
        assert_eq!(
            peer.tc_word(3, THREAD_CONTEXT_THREAD_ID_OFFSET)
                .load(Ordering::Acquire),
            1
        );
        assert!(
            peer.tc_wide(3, THREAD_CONTEXT_ACKED_TIME_OFFSET)
                .load(Ordering::Acquire)
                > 0
        );
        peer.counts(1, 0, 1);
        *context.frame_mut() = output.clone();
        context.complete(Stop::Boundary(ExitKind::Syscall)).unwrap();
        assert_eq!(peer.read_frame(3), output);
        assert_eq!(
            peer.read::<[u8; THREAD_CONTEXT_FP_STATE_SIZE - FP_BYTES]>(
                3,
                THREAD_CONTEXT_FP_STATE_OFFSET + FP_BYTES
            ),
            tail
        );
        assert_eq!(
            peer.tc_word(3, THREAD_CONTEXT_STATE_OFFSET)
                .load(Ordering::Acquire),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        assert_eq!(
            peer.tc_word(3, THREAD_CONTEXT_THREAD_ID_OFFSET)
                .load(Ordering::Acquire),
            SYSTRAP_INVALID_THREAD_ID
        );
        assert_eq!(
            peer.tc_word(3, THREAD_CONTEXT_LAST_THREAD_ID_OFFSET)
                .load(Ordering::Acquire),
            1
        );
        assert!(
            peer.tc_wide(3, THREAD_CONTEXT_STATE_CHANGED_TIME_OFFSET)
                .load(Ordering::Acquire)
                > 0
        );
        assert_eq!(
            peer.read::<i64>(3, THREAD_CONTEXT_SIGNO_OFFSET),
            i64::from(libc::SIGSYS)
        );
        assert_eq!(
            peer.read::<i32>(3, THREAD_CONTEXT_SIGNAL_INFO__SIGNO_OFFSET),
            libc::SIGSYS
        );
        assert_eq!(
            peer.read::<u64>(3, THREAD_CONTEXT_SIGNAL_INFO__FIELDS_OFFSET),
            output.pc
        );
        assert_eq!(
            peer.read::<u32>(3, THREAD_CONTEXT_SIGNAL_INFO__FIELDS_OFFSET + 8),
            output.gpr[8] as u32
        );
        assert_eq!(
            peer.slot(index).load(Ordering::Acquire),
            u64::from(SYSTRAP_INVALID_CONTEXT_ID)
        );
        peer.counts(1, 0, 0);
        drop(worker);
        peer.counts(0, 0, 0);
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn pending_interrupt_returns_fault_without_exporting_an_executed_guest_frame() {
    if Fixture::child(
        "completion::pending_interrupt_returns_fault_without_exporting_an_executed_guest_frame",
    ) {
        return;
    }
    let fixture = Fixture::new();
    {
        let queue = fixture.queue().unwrap();
        let input = Fixture::frame(0x71c4);
        fixture.peer.seed(2, &input);
        fixture
            .peer
            .tc_word(2, THREAD_CONTEXT_INTERRUPT_OFFSET)
            .store(1, Ordering::Release);
        fixture.peer.enqueue(2);
        let mut worker = fixture.thread(&queue, 1).unwrap();
        let mut context = worker.wait(&RunControl::default()).unwrap().unwrap();
        let event = context
            .take_interrupt()
            .expect("queued interrupt must precede guest entry");
        let Stop::Fault(ref fault) = event else {
            panic!("interrupt must be a fault event")
        };
        assert_eq!(fault.signal(), libc::SIGCHLD);
        assert!(context.take_interrupt().is_none());
        assert_eq!(context.frame(), &input);
        context.complete(event).unwrap();
        assert_eq!(fixture.peer.read_frame(2), input);
        assert_eq!(
            fixture
                .peer
                .tc_word(2, THREAD_CONTEXT_STATE_OFFSET)
                .load(Ordering::Acquire),
            SYSMSG__CONTEXT_STATE_FAULT
        );
        assert_eq!(
            fixture.peer.read::<i64>(2, THREAD_CONTEXT_SIGNO_OFFSET),
            i64::from(libc::SIGCHLD)
        );
        fixture.peer.counts(1, 0, 0);
        drop(worker);
        fixture.peer.counts(0, 0, 0);
    }
    drop(fixture);
    Fixture::complete();
}
