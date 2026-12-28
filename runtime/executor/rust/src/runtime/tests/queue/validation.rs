mod pins;

use super::*;

#[test]
fn queue_rejects_geometry_permissions_sources_holes_and_backing_aliases() {
    for case in 0..7 {
        let mut fixture = Fixture::new();
        match case {
            0 => Fixture::invalid(unsafe {
                DispatchQueue::new(
                    &mut fixture.space.lock().unwrap(),
                    Q_LOGICAL + 1,
                    CTX_LOGICAL,
                    &fixture.resource,
                    1,
                )
            }),
            1 => Fixture::invalid(unsafe {
                DispatchQueue::new(
                    &mut fixture.space.lock().unwrap(),
                    Q_LOGICAL,
                    Q_LOGICAL,
                    &fixture.resource,
                    1,
                )
            }),
            2 => {
                let host_page = fixture.space.lock().unwrap().host_page_size();
                fixture.remap(Q_LOGICAL, host_page, 0, libc::PROT_READ, libc::MAP_SHARED);
                Fixture::invalid(fixture.queue());
            }
            3 => {
                let other = Fixture::new();
                Fixture::invalid(unsafe {
                    DispatchQueue::new(
                        &mut fixture.space.lock().unwrap(),
                        Q_LOGICAL,
                        CTX_LOGICAL,
                        &other.resource,
                        1,
                    )
                });
            }
            4 => {
                let mut space = fixture.space.lock().unwrap();
                let host_page = space.host_page_size();
                unsafe { space.unmap(CTX_LOGICAL + CTX_BYTES - host_page, host_page) }.unwrap();
                drop(space);
                Fixture::invalid(fixture.queue());
            }
            5 => {
                fixture.remap(
                    CTX_LOGICAL,
                    CTX_BYTES,
                    0,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                );
                Fixture::invalid(fixture.queue());
            }
            6 => {
                Fixture::invalid(unsafe {
                    DispatchQueue::new(
                        &mut fixture.space.lock().unwrap(),
                        Q_LOGICAL,
                        Q_BYTES,
                        &fixture.resource,
                        1,
                    )
                });
                // 第二段不在 stub，不能让第一段被提前 pin。
                let host_page = fixture.space.lock().unwrap().host_page_size();
                fixture.remap(
                    Q_LOGICAL,
                    host_page,
                    0,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                );
            }
            _ => unreachable!(),
        }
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
            let control = RunControl::default();
            fixture.peer.seed(3, &Fixture::frame(19));
            if !invalid_id {
                fixture
                    .peer
                    .tc_word(3, CONTEXT_SLOT_DOORBELL_OFFSET)
                    .store(DOORBELL_DONE_FAULT_DETACHED, Ordering::Release);
            }
            let index = fixture
                .peer
                .enqueue(if invalid_id { MAX_CONTEXTS } else { 3 });
            let mut worker = fixture.thread(&queue, 1);
            let error = worker.wait(&control).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                fixture
                    .peer
                    .word(DISPATCH_QUEUE_HEAD_OFFSET)
                    .load(Ordering::Acquire),
                index.wrapping_add(1)
            );
        }
        drop(fixture);
    }
    Fixture::complete();
}
