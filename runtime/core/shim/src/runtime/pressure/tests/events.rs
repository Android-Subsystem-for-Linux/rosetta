use super::*;
use std::sync::mpsc;

struct ChannelSink(mpsc::Sender<(Snapshot, u32)>);

impl PressureSink for ChannelSink {
    fn on_snapshot(&self, snapshot: Snapshot, reserve: u32) -> io::Result<()> {
        self.0
            .send((snapshot, reserve))
            .map_err(|_| io::Error::from_raw_os_error(libc::EPIPE))
    }
}

#[test]
fn bursts_coalesce_and_stop_interrupts_wait_and_sleep() {
    let wake = Arc::new(PressureWake::default());
    for _ in 0..1000 {
        wake.changed();
    }
    assert_eq!(wake.wait_for(Duration::from_secs(5)), WaitOutcome::Event);
    assert_eq!(
        wake.wait_for(Duration::from_millis(5)),
        WaitOutcome::Timeout
    );

    let bg_wake = Arc::clone(&wake);
    let waiter = std::thread::spawn(move || bg_wake.wait_for(Duration::from_secs(30)));
    std::thread::sleep(Duration::from_millis(10));
    wake.changed();
    assert_eq!(waiter.join().unwrap(), WaitOutcome::Event);

    let bg_wake = Arc::clone(&wake);
    let sleeper =
        std::thread::spawn(move || bg_wake.sleep_until(Instant::now() + Duration::from_secs(30)));
    std::thread::sleep(Duration::from_millis(10));
    wake.stop();
    assert!(!sleeper.join().unwrap());
    assert_eq!(wake.wait_for(Duration::from_secs(5)), WaitOutcome::Stopped);
}

#[test]
fn monitor_initial_snapshot_and_clean_stop() {
    let wake = Arc::new(PressureWake::default());
    let mut monitor = PressureMonitor::new(Arc::clone(&wake)).unwrap();
    let initial = monitor.initial_snapshot().unwrap();
    assert!(initial.open_count >= 1);
    assert!(initial.soft_limit <= i32::MAX as u32);

    let (tx, rx) = mpsc::channel();
    let sink = ChannelSink(tx);
    let runner = std::thread::spawn(move || monitor.run(&sink));
    wake.stop();
    runner.join().unwrap().unwrap();
    assert!(rx.try_recv().is_err());
}
