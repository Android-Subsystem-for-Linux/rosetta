use super::*;

#[test]
fn invalid_thread_initialization_never_changes_message_or_active_count() {
    for case in 0..4 {
        let fixture = Fixture::new();
        let queue = fixture.queue().unwrap();
        let address = Fixture::msg(1);
        let peer = fixture.peer;
        match case {
            0 => peer
                .msg_word(1, MSG_STATE_OFFSET)
                .store(SYSMSG__THREAD_STATE_NONE, Ordering::Release),
            1 => peer
                .msg_word(1, MSG_THREAD_ID_OFFSET)
                .store(9, Ordering::Release),
            2 => unsafe {
                let host = fixture
                    .space
                    .lock()
                    .unwrap()
                    .host_address(address, MSG_SIZE as u64)
                    .unwrap();
                ((host + MSG_SELF_OFFSET as u64) as *mut u64).write_volatile(address + PAGE);
            },
            3 => (),
            _ => unreachable!(),
        }
        let before = peer.msg_bytes(address);
        let id = if case == 3 {
            SYSTRAP_INVALID_THREAD_ID
        } else {
            1
        };
        Fixture::invalid(unsafe {
            QueueThread::new(
                &queue,
                &mut fixture.space.lock().unwrap(),
                address,
                id,
                &fixture.resource,
            )
        });
        assert_eq!(peer.msg_bytes(address), before);
        peer.counts(0, 0, 0);
        assert_eq!(
            peer.word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
                .load(Ordering::Acquire),
            1
        );
    }
}

#[test]
fn thread_rejects_aliased_backing_before_writing_asleep_or_registering() {
    for source in [0, Q_BYTES] {
        let mut fixture = Fixture::new();
        let address = Fixture::msg(1);
        fixture.remap(
            address,
            PAGE,
            source,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
        );
        let queue = fixture.queue().unwrap();
        let host = fixture.initialize_message(address, 1);
        let before = unsafe { (host as *const [u8; MSG_SIZE]).read_volatile() };
        Fixture::invalid(fixture.thread(&queue, 1));
        assert_eq!(
            unsafe { (host as *const [u8; MSG_SIZE]).read_volatile() },
            before
        );
        fixture.peer.counts(0, 0, 0);
    }
}

#[test]
fn failed_thread_pin_keeps_message_and_queue_counters_unchanged() {
    let fixture = Fixture::new();
    let queue = fixture.queue().unwrap();
    // 完整同源 RW 的低位别名通过既有校验，但不属于可固定的 stub。
    let address = MSG_OFFSET + PAGE;
    let host = fixture.initialize_message(address, 1);
    let before = unsafe { (host as *const [u8; MSG_SIZE]).read_volatile() };
    Fixture::invalid(unsafe {
        QueueThread::new(
            &queue,
            &mut fixture.space.lock().unwrap(),
            address,
            1,
            &fixture.resource,
        )
    });
    assert_eq!(
        unsafe { (host as *const [u8; MSG_SIZE]).read_volatile() },
        before
    );
    fixture.peer.counts(0, 0, 0);
    assert_eq!(
        fixture
            .peer
            .word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
            .load(Ordering::Acquire),
        1
    );
}
