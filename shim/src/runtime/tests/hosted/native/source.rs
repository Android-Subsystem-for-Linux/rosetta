use super::*;

#[test]
fn an_external_pwrite_and_truncate_replace_the_warm_target_without_losing_the_frame() {
    if Fixture::child(
        "native::source::an_external_pwrite_and_truncate_replace_the_warm_target_without_losing_the_frame",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    fixture.native_program();
    let input = Fixture::frame(FIRST);
    fixture.native_call(&input, 9);
    fixture.native_call(&input, 9);

    // The caller is unchanged and executable. This is an actual external FD
    // write, with no guest IC or mapping notification to invalidate its callee.
    let replacement = 0x9100_3400u32.to_le_bytes(); // ADD x0,x0,#13.
    assert_eq!(
        rustix::io::pwrite(&fixture.extra.fd, &replacement, CALLEE - SECOND).unwrap(),
        replacement.len()
    );
    fixture.native_call(&input, 13);
    fixture.native_call(&input, 13);

    // Keep the EXEC VMA and the hot source; only the real callee backing dies.
    // Do not touch the Sentry alias after EOF: it must fault inside the real
    // Executor source-load fixup/fetch path, with the already completed BL LR.
    rustix::fs::ftruncate(&fixture.extra.fd, 0).unwrap();
    fixture.native_fetch_fault(
        &input,
        libc::SIGBUS,
        linux_raw_sys::general::BUS_ADRERR as i32,
    );
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
