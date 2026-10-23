use super::*;

#[test]
fn the_next_real_context_observes_same_page_pwrite_and_backing_eof() {
    if Fixture::child(
        "call_region::source::the_next_real_context_observes_same_page_pwrite_and_backing_eof",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    fixture.call_region_program(9);
    let mut input = Fixture::frame(SECOND);
    input.gpr[0] = 1;
    fixture.call_region_run(&input, 9);
    fixture.call_region_run(&input, 9);
    fixture.call_region_capture("source-old");
    let old = fixture.executor.observed_code();

    // Previous TC is complete; mutate only an actual continuation instruction
    // through the backing FD, without IC or a new mapping notification.
    let replacement = 0x9100_3421u32.to_le_bytes(); // ADD X1,X1,#13.
    assert_eq!(
        rustix::io::pwrite(&fixture.extra.fd, &replacement, 12).unwrap(),
        4
    );
    fixture.call_region_run(&input, 13);
    let changed = fixture.executor.observed_code();
    assert!(changed.publication_epoch > old.publication_epoch);
    fixture.call_region_run(&input, 13);
    assert_eq!(fixture.executor.observed_code(), changed);
    fixture.call_region_capture("source-pwrite");

    // Entry and callee share the same real file page. EOF kills the entry too:
    // the next Context must fault before SUB/BL, preserving the original LR.
    rustix::fs::ftruncate(&fixture.extra.fd, 0).unwrap();
    fixture.enqueue(&input, false);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_FAULT
    );
    assert_eq!(fixture.read_frame(), input);
    assert_eq!(
        fixture.tc_read::<i64>(THREAD_CONTEXT_SIGNO_OFFSET),
        i64::from(libc::SIGBUS)
    );
    assert_eq!(
        fixture.tc_read::<i32>(THREAD_CONTEXT_SIGNAL_INFO__CODE_OFFSET),
        linux_raw_sys::general::BUS_ADRERR as i32
    );
    assert_eq!(
        fixture.tc_read::<u64>(THREAD_CONTEXT_SIGNAL_INFO__FIELDS_OFFSET),
        SECOND
    );
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
