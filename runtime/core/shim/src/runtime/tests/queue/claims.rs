use super::*;

#[test]
fn dropped_claim_returns_unexpected_death_once_and_preserves_unexported_payload() {
    if Fixture::child(
        "claims::dropped_claim_returns_unexpected_death_once_and_preserves_unexported_payload",
    ) {
        return;
    }
    let fixture = Fixture::new();
    {
        let queue = fixture.queue().unwrap();
        let control = RunControl::default();
        let input = Fixture::frame(0x18ae);
        fixture.peer.seed(1, &input);
        fixture.peer.enqueue(1);
        let mut worker = fixture.thread(&queue, 1);
        let mut context = worker.wait(&control).unwrap().unwrap();
        context.frame_mut().gpr[8] ^= 0x19ff;
        drop(context);
        assert_eq!(
            fixture
                .peer
                .tc_word(1, CONTEXT_SLOT_DOORBELL_OFFSET)
                .load(Ordering::Acquire)
                & DOORBELL_STATE_MASK,
            DOORBELL_UNEXPECTED_DEATH
        );
        assert_eq!(
            fixture
                .peer
                .tc_word(1, CONTEXT_SLOT_OWNER_TID_OFFSET)
                .load(Ordering::Acquire),
            INVALID_THREAD_ID
        );
        assert_eq!(fixture.peer.read_frame(1), input);
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn queue_claims_cross_u32_wrap_cleanly() {
    if Fixture::child("claims::queue_claims_cross_u32_wrap_cleanly") {
        return;
    }
    let fixture = Fixture::new();
    fixture.peer.indices(u32::MAX);
    {
        let queue = fixture.queue().unwrap();
        let control = RunControl::default();
        let mut worker = fixture.thread(&queue, 1);
        for id in [0, 1, MAX_CONTEXTS - 1] {
            let input = Fixture::frame(u64::from(id) + 1);
            fixture.peer.seed(id, &input);
            let index = fixture.peer.enqueue(id);
            let context = worker.wait(&control).unwrap().unwrap();
            assert_eq!((context.id(), context.frame()), (id, &input));
            context
                .complete(Stop::Boundary(ExitKind::Syscall), &control)
                .unwrap();
            assert_eq!(
                fixture
                    .peer
                    .word(DISPATCH_QUEUE_HEAD_OFFSET)
                    .load(Ordering::Acquire),
                index.wrapping_add(1)
            );
            assert_eq!(
                fixture
                    .peer
                    .tc_word(id, CONTEXT_SLOT_DOORBELL_OFFSET)
                    .load(Ordering::Acquire)
                    & DOORBELL_STATE_MASK,
                DOORBELL_DONE_SYSCALL_DETACHED
            );
        }
    }
    drop(fixture);
    Fixture::complete();
}
