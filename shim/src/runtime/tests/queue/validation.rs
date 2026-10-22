mod pins;
mod threads;

use super::*;

#[test]
fn queue_rejects_geometry_permissions_sources_holes_and_backing_aliases() {
    for case in 0..8 {
        let mut fixture = Fixture::new();
        match case {
            0 => Fixture::invalid(unsafe {
                Queue::new(
                    &mut fixture.space.lock().unwrap(),
                    Q_LOGICAL + 1,
                    CTX_LOGICAL,
                    &fixture.resource,
                    1,
                )
            }),
            1 => Fixture::invalid(unsafe {
                Queue::new(
                    &mut fixture.space.lock().unwrap(),
                    Q_LOGICAL,
                    Q_LOGICAL,
                    &fixture.resource,
                    1,
                )
            }),
            2 => Fixture::invalid(unsafe {
                Queue::new(
                    &mut fixture.space.lock().unwrap(),
                    Q_LOGICAL,
                    CTX_LOGICAL,
                    &fixture.resource,
                    0,
                )
            }),
            3 => {
                fixture.remap(Q_LOGICAL, PAGE, 0, libc::PROT_READ, libc::MAP_SHARED);
                Fixture::invalid(fixture.queue());
            }
            4 => {
                let other = Fixture::new();
                Fixture::invalid(unsafe {
                    Queue::new(
                        &mut fixture.space.lock().unwrap(),
                        Q_LOGICAL,
                        CTX_LOGICAL,
                        &other.resource,
                        1,
                    )
                });
            }
            5 => {
                unsafe {
                    fixture
                        .space
                        .lock()
                        .unwrap()
                        .unmap(CTX_LOGICAL + CTX_BYTES - PAGE, PAGE)
                }
                .unwrap();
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
            7 => {
                Fixture::invalid(unsafe {
                    Queue::new(
                        &mut fixture.space.lock().unwrap(),
                        Q_LOGICAL,
                        Q_BYTES,
                        &fixture.resource,
                        1,
                    )
                });
                // 第二段不在 stub，不能让第一段被提前 pin。
                fixture.remap(
                    Q_LOGICAL,
                    PAGE,
                    0,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                );
            }
            _ => unreachable!(),
        }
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
            let stop = RunControl::default();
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
