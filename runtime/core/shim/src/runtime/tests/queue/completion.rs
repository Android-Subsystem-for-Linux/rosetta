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
        let control = RunControl::default();
        let peer = fixture.peer;
        let input = Fixture::frame(0x7891_2365_4112_abc0);
        let output = Fixture::frame(0x8194_3197_08a3_fff0);
        peer.seed_with_flags(3, &input, FLAG_FP_DIRTY | FLAG_SAMPLE_TICKS);
        peer.write(3, CONTEXT_SLOT_SIGNAL_INFO_SIGNO_OFFSET, 0x1234_5678i32);
        let index = peer.enqueue(3);
        let mut worker = fixture.thread(&queue, 1);
        let mut context = worker.wait(&control).unwrap().unwrap();
        assert_eq!(context.id(), 3);
        assert_eq!(context.frame(), &input);
        assert_eq!(
            peer.tc_word(3, CONTEXT_SLOT_OWNER_TID_OFFSET)
                .load(Ordering::Acquire),
            1
        );
        *context.frame_mut() = output.clone();
        context
            .complete(Stop::Boundary(ExitKind::Syscall), &control)
            .unwrap();
        assert_eq!(peer.read_frame(3), output);
        assert_eq!(
            peer.tc_word(3, CONTEXT_SLOT_DOORBELL_OFFSET)
                .load(Ordering::Acquire)
                & DOORBELL_STATE_MASK,
            DOORBELL_DONE_SYSCALL_DETACHED
        );
        assert_eq!(
            peer.tc_word(3, CONTEXT_SLOT_OWNER_TID_OFFSET)
                .load(Ordering::Acquire),
            INVALID_THREAD_ID
        );
        assert_eq!(
            peer.tc_word(3, CONTEXT_SLOT_LAST_OWNER_TID_OFFSET)
                .load(Ordering::Acquire),
            1
        );
        assert!(
            peer.tc_wide(3, CONTEXT_SLOT_DONE_TICKS_OFFSET)
                .load(Ordering::Acquire)
                > 0
        );
        // syscall 完成热路径不写 SignalInfo。
        assert_eq!(
            peer.read::<i32>(3, CONTEXT_SLOT_SIGNAL_INFO_SIGNO_OFFSET),
            0x1234_5678i32
        );
        assert_eq!(
            peer.word(DISPATCH_QUEUE_HEAD_OFFSET)
                .load(Ordering::Acquire),
            index.wrapping_add(1)
        );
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
        let control = RunControl::default();
        let input = Fixture::frame(0x71c4);
        fixture.peer.seed(2, &input);
        fixture
            .peer
            .tc_word(2, CONTEXT_SLOT_INTERRUPT_OFFSET)
            .store(1, Ordering::Release);
        fixture.peer.enqueue(2);
        let mut worker = fixture.thread(&queue, 1);
        let mut context = worker.wait(&control).unwrap().unwrap();
        let event = context
            .take_interrupt()
            .expect("queued interrupt must precede guest entry");
        let Stop::Fault(ref fault) = event else {
            panic!("interrupt must be a fault event")
        };
        assert_eq!(fault.signal(), libc::SIGCHLD);
        assert!(context.take_interrupt().is_none());
        assert_eq!(context.frame(), &input);
        context.complete(event, &control).unwrap();
        assert_eq!(fixture.peer.read_frame(2), input);
        assert_eq!(
            fixture
                .peer
                .tc_word(2, CONTEXT_SLOT_DOORBELL_OFFSET)
                .load(Ordering::Acquire)
                & DOORBELL_STATE_MASK,
            DOORBELL_DONE_FAULT_DETACHED
        );
        assert_eq!(
            fixture
                .peer
                .read::<i32>(2, CONTEXT_SLOT_SIGNAL_INFO_SIGNO_OFFSET),
            libc::SIGCHLD
        );
    }
    drop(fixture);
    Fixture::complete();
}
