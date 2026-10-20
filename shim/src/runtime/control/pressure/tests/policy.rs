use super::*;

impl Snapshot {
    fn headroom(free: u32) -> Self {
        Self {
            soft_limit: 1024,
            open_count: 1024 - free,
        }
    }
}

#[test]
fn pressure_bands_keep_entry_thresholds_and_recovery_hysteresis() {
    for (previous, free, expected) in [
        (Band::Normal, 0, Band::Critical),
        (Band::Normal, 64, Band::Critical),
        (Band::Normal, 65, Band::Tight),
        (Band::Normal, 128, Band::Tight),
        (Band::Normal, 129, Band::Normal),
        (Band::Critical, 127, Band::Critical),
        (Band::Critical, 128, Band::Tight),
        (Band::Critical, 255, Band::Tight),
        (Band::Critical, 256, Band::Normal),
        (Band::Tight, 64, Band::Critical),
        (Band::Tight, 65, Band::Tight),
        (Band::Tight, 255, Band::Tight),
        (Band::Tight, 256, Band::Normal),
    ] {
        assert_eq!(
            PressureMonitor::classify(previous, Snapshot::headroom(free)),
            expected,
            "previous={previous:?}, free={free}"
        );
    }
    for (previous, free, expected) in [
        (Band::Normal, 1024, Band::Tight),
        (Band::Normal, 1025, Band::Normal),
        (Band::Tight, 2047, Band::Tight),
        (Band::Tight, 2048, Band::Normal),
    ] {
        assert_eq!(
            PressureMonitor::classify(
                previous,
                Snapshot {
                    soft_limit: 8192,
                    open_count: 8192 - free,
                }
            ),
            expected
        );
    }
    assert_eq!(
        PressureMonitor::classify(
            Band::Normal,
            Snapshot {
                soft_limit: 0,
                open_count: 100,
            }
        ),
        Band::Critical
    );
}

#[test]
fn reports_follow_significant_changes_instead_of_every_sample() {
    let previous = Snapshot {
        soft_limit: 1024,
        open_count: 100,
    };
    for (open_count, expected) in [(100, false), (101, false), (214, false), (215, true)] {
        assert_eq!(
            PressureMonitor::significant(
                previous,
                Snapshot {
                    open_count,
                    ..previous
                },
                Band::Normal,
                Band::Normal
            ),
            expected
        );
    }
    assert!(PressureMonitor::significant(
        previous,
        Snapshot {
            soft_limit: 1025,
            open_count: 101
        },
        Band::Normal,
        Band::Normal
    ));
    assert!(PressureMonitor::significant(
        Snapshot::headroom(129),
        Snapshot::headroom(128),
        Band::Normal,
        Band::Tight
    ));
    assert!(PressureMonitor::significant(
        Snapshot::headroom(24),
        Snapshot::headroom(23),
        Band::Critical,
        Band::Critical
    ));
    assert!(!PressureMonitor::significant(
        Snapshot::headroom(24),
        Snapshot::headroom(25),
        Band::Critical,
        Band::Critical
    ));
}

#[test]
fn stable_sampling_backs_off_but_activity_and_pressure_restore_fast_sampling() {
    let mut interval = Duration::from_millis(250);
    assert_eq!(
        PressureMonitor::next_interval(Band::Normal, false, interval),
        Duration::from_millis(500)
    );
    for _ in 0..32 {
        interval = PressureMonitor::next_interval(Band::Normal, false, interval);
    }
    assert_eq!(interval, Duration::from_secs(30));
    for (band, activity, expected) in [
        (Band::Normal, true, 250),
        (Band::Tight, false, 250),
        (Band::Tight, true, 250),
        (Band::Critical, false, 50),
        (Band::Critical, true, 50),
    ] {
        assert_eq!(
            PressureMonitor::next_interval(band, activity, interval),
            Duration::from_millis(expected)
        );
    }
}
