use super::*;

#[test]
fn a_warm_call_target_loses_execute_on_success_and_partial_mprotect_failure() {
    if Fixture::child(
        "native::permissions::a_warm_call_target_loses_execute_on_success_and_partial_mprotect_failure",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    fixture.native_program();
    let input = Fixture::frame(FIRST);
    for partial in [false, true] {
        // Both the source and actual callee/return targets have run unchanged.
        fixture.native_call(&input, 9);
        fixture.native_call(&input, 9);
        let length = if partial { 2 * PAGE } else { PAGE };
        assert_eq!(
            fixture.request(
                libc::SYS_mprotect,
                [SECOND, length, libc::PROT_READ as u64, 0, 0, 0]
            ),
            0,
            "ProtectIfMapped downgrades mapped pages and silently skips trailing holes"
        );
        fixture.native_fetch_fault(
            &input,
            libc::SIGSEGV,
            linux_raw_sys::general::SEGV_ACCERR as i32,
        );
        let syndrome = fixture.tc_read::<u64>(CONTEXT_SLOT_SIG_ERROR_OFFSET);
        assert_eq!((syndrome >> 26) & 0x3f, 0x20);
        assert_eq!(syndrome & 0x3f, 0xf);
        assert_eq!(
            fixture.request(libc::SYS_mprotect, [SECOND, PAGE, RX as u64, 0, 0, 0]),
            0,
            "ProtectIfMapped intersects with existing PROT_READ instead of failing"
        );
        fixture.native_fetch_fault(
            &input,
            libc::SIGSEGV,
            linux_raw_sys::general::SEGV_ACCERR as i32,
        );
        fixture.map(SECOND, PAGE, RX, 11, 0, false);
        fixture.native_call(&input, 9);
    }
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    Fixture::complete();
}
