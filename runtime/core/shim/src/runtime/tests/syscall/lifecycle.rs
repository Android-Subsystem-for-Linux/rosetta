use super::*;
use std::sync::mpsc;

#[test]
fn idle_stop_joins_before_the_address_space_is_released() {
    if Fixture::child("lifecycle::idle_stop_joins_before_the_address_space_is_released") {
        return;
    }
    for _ in 0..24 {
        let mut fixture = Fixture::new();
        {
            let message = fixture.message().unwrap();
            let stop = RunControl::default();
            thread::scope(|scope| {
                let worker = scope.spawn(|| unsafe {
                    message.serve(&stop, |_, _| panic!("no Sentry request was published"))
                });
                stop.request_stop().unwrap();
                while !worker.is_finished() {
                    message.wake_for_shutdown().unwrap();
                    thread::yield_now();
                }
                worker.join().unwrap().unwrap();
            });
            assert_eq!(fixture.peer.req_seq().load(Ordering::Acquire), 0);
            assert_eq!(fixture.peer.result().load(Ordering::Acquire), SENTINEL);
        }
        drop(fixture);
    }
    Fixture::complete();
}

#[test]
fn stop_during_dispatch_does_not_forge_a_sentry_completion() {
    if Fixture::child("lifecycle::stop_during_dispatch_does_not_forge_a_sentry_completion") {
        return;
    }
    let mut fixture = Fixture::new();
    {
        let message = fixture.message().unwrap();
        let peer = fixture.peer;
        let stop = RunControl::default();
        thread::scope(|scope| {
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let message_ref = &message;
            let stop_ref = &stop;
            let worker = scope.spawn(move || unsafe {
                message_ref.serve(stop_ref, |number, arguments| {
                    assert_eq!((number, arguments), (17, [31; 6]));
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(719)
                })
            });
            let sequence = peer.publish(17, [31; 6]);
            let caller = scope.spawn(move || peer.wait(sequence, Duration::from_secs(1)));
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            thread::sleep(Duration::from_millis(5));
            stop.request_stop().unwrap();
            for _ in 0..1000 {
                assert_eq!(message.wake_for_shutdown().unwrap(), 0);
            }
            assert!(
                !caller.is_finished(),
                "a shutdown wake must not complete Sentry's reply wait"
            );
            release_tx.send(()).unwrap();
            while !worker.is_finished() {
                assert_eq!(message.wake_for_shutdown().unwrap(), 0);
                thread::yield_now();
            }
            worker.join().unwrap().unwrap();
            assert_eq!(
                caller.join().unwrap().unwrap_err().raw_os_error(),
                Some(libc::ETIMEDOUT)
            );
        });
        assert_eq!(fixture.peer.req_seq().load(Ordering::Acquire), 1);
        assert_eq!(fixture.peer.result().load(Ordering::Acquire), 719);
    }
    drop(fixture);
    Fixture::complete();
}
