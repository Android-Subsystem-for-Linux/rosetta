use super::*;

#[test]
fn zero_minimum_reserves_default_capacity_and_executes_at_its_final_page() {
    if Fixture::child(
        "defaults::zero_minimum_reserves_default_capacity_and_executes_at_its_final_page",
    ) {
        return;
    }
    let mut fixture = Fixture::new(0);
    assert_eq!(fixture.ready.capacity, 336 << 30);
    let last = fixture.ready.capacity - PAGE;
    fixture.map(last, PAGE, RW, 3, CODE_FILE, false);
    let tid = fixture.start();
    let mut input = Fixture::frame(LOOP);
    input.gpr[0] = last;
    input.gpr[1] = 0x4a71_39df_8814_cc02;
    fixture.enqueue(&input, false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while fixture.memory.wide(CODE_FILE).load(Ordering::Acquire) != input.gpr[1] {
        assert!(
            Instant::now() < deadline,
            "guest did not write the final page of the real default window"
        );
        assert_eq!(
            fixture
                .tc_word(CONTEXT_SLOT_DOORBELL_OFFSET)
                .load(Ordering::Acquire)
                & DOORBELL_STATE_MASK,
            DOORBELL_RUN_QUEUED
        );
        thread::yield_now();
    }
    fixture.executor.close().unwrap();
    assert_eq!(
        fixture
            .tc_word(CONTEXT_SLOT_DOORBELL_OFFSET)
            .load(Ordering::Acquire)
            & DOORBELL_STATE_MASK,
        DOORBELL_UNEXPECTED_DEATH
    );
    assert_eq!(fixture.read_frame(), input);
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    eprintln!(
        "Hosted: minimum_capacity=0; real 336GiB reservation and native store into its final mapped page; close/join/release"
    );
    Fixture::complete();
}
