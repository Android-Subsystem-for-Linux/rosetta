use super::*;

fn thread_nice(tid: i32) -> io::Result<i32> {
    // SAFETY: `getpriority(PRIO_PROCESS, tid)` reads a single live thread's nice value without
    // modifying memory; clearing errno distinguishes `-1` nice from an error return.
    unsafe {
        #[cfg(target_os = "android")]
        let errno_ptr = libc::__errno();
        #[cfg(target_os = "linux")]
        let errno_ptr = libc::__errno_location();
        *errno_ptr = 0;
        let prio = libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t);
        if prio == -1 && *errno_ptr != 0 {
            return Err(io::Error::from_raw_os_error(*errno_ptr));
        }
        Ok(prio)
    }
}

#[test]
fn set_process_priority_validates_bounds_and_demotes_live_exec_thread() {
    if Fixture::child(
        "priority::set_process_priority_validates_bounds_and_demotes_live_exec_thread",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    assert_eq!(
        fixture
            .executor
            .set_process_priority(-1)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        fixture
            .executor
            .set_process_priority(20)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );

    let tid = fixture.start();
    fixture.executor.set_process_priority(15).unwrap();
    assert!(thread_nice(tid).unwrap() >= 15);
    fixture.executor.set_process_priority(19).unwrap();
    assert_eq!(thread_nice(tid).unwrap(), 19);
    // Raising back to base nice must never terminate the executor even when RLIMIT_NICE=0 causes EPERM.
    fixture.executor.set_process_priority(0).unwrap();

    fixture.finish(Some(tid));
    Fixture::complete();
}
