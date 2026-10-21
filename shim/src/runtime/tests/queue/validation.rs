use super::*;

#[test]
fn queue_rejects_geometry_permissions_sources_holes_and_backing_aliases() {
    for case in 0..7 {
        let mut fixture = Fixture::new();
        match case {
            0 => Fixture::invalid(unsafe {
                Queue::new(
                    &fixture.space,
                    Q_LOGICAL + 1,
                    CTX_LOGICAL,
                    &fixture.resource,
                    1,
                )
            }),
            1 => Fixture::invalid(unsafe {
                Queue::new(&fixture.space, Q_LOGICAL, Q_LOGICAL, &fixture.resource, 1)
            }),
            2 => Fixture::invalid(unsafe {
                Queue::new(&fixture.space, Q_LOGICAL, CTX_LOGICAL, &fixture.resource, 0)
            }),
            3 => {
                fixture.remap(Q_LOGICAL, PAGE, 0, libc::PROT_READ, libc::MAP_SHARED);
                Fixture::invalid(fixture.queue());
            }
            4 => {
                let other = Fixture::new();
                Fixture::invalid(unsafe {
                    Queue::new(&fixture.space, Q_LOGICAL, CTX_LOGICAL, &other.resource, 1)
                });
            }
            5 => {
                unsafe { fixture.space.unmap(CTX_LOGICAL + CTX_BYTES - PAGE, PAGE) }.unwrap();
                Fixture::invalid(fixture.queue());
            }
            6 => {
                fixture.remap(
                    CTX_LOGICAL,
                    CTX_BYTES,
                    0,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                );
                Fixture::invalid(fixture.queue());
            }
            _ => unreachable!(),
        }
        fixture.peer.counts(0, 0, 0);
    }
}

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
            QueueThread::new(&queue, &fixture.space, address, id, &fixture.resource)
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
        let host = fixture
            .space
            .host_address(address, MSG_SIZE as u64)
            .unwrap();
        unsafe {
            (host as *mut u8).write_bytes(0, MSG_SIZE);
            ((host + MSG_SELF_OFFSET as u64) as *mut u64).write_volatile(address);
            ((host + MSG_THREAD_ID_OFFSET as u64) as *mut u32).write_volatile(1);
            (&*((host + MSG_STATE_OFFSET as u64) as *const AtomicU32))
                .store(SYSMSG__THREAD_STATE_INITIALIZING, Ordering::Release);
        }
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
fn invalid_queued_ids_and_nonrunnable_state_return_errors_without_fake_completion() {
    if Fixture::child(
        "validation::invalid_queued_ids_and_nonrunnable_state_return_errors_without_fake_completion",
    ) {
        return;
    }
    for invalid_id in [false, true] {
        let fixture = Fixture::new();
        {
            let queue = fixture.queue().unwrap();
            fixture.peer.seed(3, &Fixture::frame(19));
            if !invalid_id {
                fixture
                    .peer
                    .tc_word(3, THREAD_CONTEXT_STATE_OFFSET)
                    .store(SYSMSG__CONTEXT_STATE_FAULT, Ordering::Release);
            }
            let index = fixture.peer.enqueue(if invalid_id { COUNT } else { 3 });
            let mut worker = fixture.thread(&queue, 1).unwrap();
            let stop = AtomicU32::new(0);
            let error = worker.wait(&stop).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                fixture
                    .peer
                    .word(CONTEXT_QUEUE_START_OFFSET)
                    .load(Ordering::Acquire),
                index.wrapping_add(1)
            );
            fixture.peer.counts(1, 0, 1);
            // 一个坏producer请求没有合法归还 token；外层必须退役执行器，不能继续。
            drop(worker);
            fixture.peer.counts(0, 0, 1);
        }
        drop(fixture);
    }
    Fixture::complete();
}
