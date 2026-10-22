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
        let input = Fixture::frame(0x18ae);
        fixture.peer.seed(1, &input);
        fixture.peer.enqueue(1);
        let mut worker = fixture.thread(&queue, 1).unwrap();
        let mut context = worker.wait(&RunControl::default()).unwrap().unwrap();
        context.frame_mut().gpr[8] ^= 0x19ff;
        drop(context);
        fixture.peer.counts(1, 0, 0);
        assert_eq!(
            fixture
                .peer
                .tc_word(1, THREAD_CONTEXT_STATE_OFFSET)
                .load(Ordering::Acquire),
            SYSMSG__CONTEXT_STATE_UNEXPECTED_DEATH
        );
        assert_eq!(fixture.peer.read_frame(1), input);
        drop(worker);
        fixture.peer.counts(0, 0, 0);
    }
    drop(fixture);
    Fixture::complete();
}

#[test]
fn queue_claims_cross_u32_wrap_without_consuming_extra_wakeup_tokens() {
    if Fixture::child("claims::queue_claims_cross_u32_wrap_without_consuming_extra_wakeup_tokens") {
        return;
    }
    let fixture = Fixture::new();
    fixture.peer.indices(u32::MAX);
    {
        let queue = fixture.queue().unwrap();
        let mut worker = fixture.thread(&queue, 1).unwrap();
        let stop = RunControl::default();
        for id in [0, 1, COUNT - 1] {
            let input = Fixture::frame(u64::from(id) + 1);
            fixture.peer.seed(id, &input);
            let index = fixture.peer.enqueue(id);
            let context = worker.wait(&stop).unwrap().unwrap();
            assert_eq!((context.id(), context.frame()), (id, &input));
            context.complete(Stop::Boundary(ExitKind::Syscall)).unwrap();
            assert_eq!(
                fixture
                    .peer
                    .word(CONTEXT_QUEUE_START_OFFSET)
                    .load(Ordering::Acquire),
                index.wrapping_add(1)
            );
            assert_eq!(
                fixture
                    .peer
                    .word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
                    .load(Ordering::Acquire),
                0
            );
            fixture.peer.counts(1, 0, 0);
        }
        drop(worker);
        fixture.peer.counts(0, 0, 0);
    }
    drop(fixture);
    Fixture::complete();
}
