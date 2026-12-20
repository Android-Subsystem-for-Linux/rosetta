mod device;

#[cfg(feature = "pulse-server")]
use crate::{policy::BurstGeometry, ring};
use crate::{
    policy::{ExclusiveFormatHint, ExclusivePolicy, RetryBackoff},
    wake::WakeEvent,
};
use asl_oboe::{self as oboe, HardwareFormat};
use device::{Device, DeviceError};
use std::{
    io::Write,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

pub(crate) const MAX_TAIL: Duration = Duration::from_millis(500);

pub(crate) struct OpenedDevice {
    #[cfg(feature = "pulse-server")]
    pub(crate) geometry: BurstGeometry,
    #[cfg(feature = "pulse-server")]
    pub(crate) water_floor: usize,
    #[cfg(feature = "pulse-server")]
    pub(crate) hw_latency_us: u64,
    #[cfg(feature = "pulse-server")]
    pub(crate) observer: ring::Observer,
}

pub(crate) enum OpenState {
    Opened(OpenedDevice),
    Ready,
    Backoff(Duration),
}

pub(crate) enum PumpResult {
    Active {
        wait: Duration,
        #[cfg(feature = "pulse-server")]
        high_water: usize,
        #[cfg(feature = "pulse-server")]
        water_floor: usize,
        #[cfg(feature = "pulse-server")]
        hw_latency_us: u64,
    },
    Retry(Duration),
}

/// Owned exclusively by the PA sink I/O thread.
pub(crate) struct Playback {
    rate: u32,
    wake: Arc<WakeEvent>,
    device: Option<Device>,
    exclusive: ExclusivePolicy,
    backoff: RetryBackoff,
    idle_until: Option<Instant>,
}

impl Playback {
    pub(crate) fn new(logical_rate: u32, wake: Arc<WakeEvent>) -> Self {
        Self {
            rate: logical_rate,
            wake,
            device: None,
            exclusive: ExclusivePolicy::default(),
            backoff: RetryBackoff::default(),
            idle_until: None,
        }
    }

    #[cfg(feature = "pulse-server")]
    pub(crate) fn can_rewind(&self) -> bool {
        self.device.as_ref().is_some_and(Device::can_rewind)
    }

    #[cfg(feature = "pulse-server")]
    pub(crate) fn rewind(&mut self, max_frames: usize) -> usize {
        self.device
            .as_mut()
            .map_or(0, |device| device.rewind(max_frames))
    }

    /// Stops immediately when paused, or drains remaining queued audio when idle unless the
    /// underlying stream has already disconnected.
    pub(crate) fn stop_or_drain(&mut self, paused: bool) -> Option<Duration> {
        let now = Instant::now();
        self.backoff.reset();
        if !paused && let Some(device) = &self.device {
            let error = device.state.error.load(Ordering::Acquire);
            if error != 0 {
                if error == oboe::error_disconnected_code() {
                    self.exclusive
                        .on_disconnect(now, device.device_id(), device.is_exclusive());
                }
                self.device = None;
                self.idle_until = None;
                return None;
            }
            device.state.draining.store(true, Ordering::Release);
            let deadline = self.idle_until.get_or_insert_with(|| {
                now + device
                    .latency(self.rate)
                    .saturating_add(device.period)
                    .min(MAX_TAIL)
            });
            if *deadline > now {
                return Some(*deadline - now);
            }
        }
        self.device = None;
        self.idle_until = None;
        None
    }

    /// Ensures an Oboe stream is open before rendering so PulseAudio can first synchronize the
    /// sink's dynamic latency range, `max_rewind`, and `max_request`.
    pub(crate) fn ensure_open(&mut self) -> OpenState {
        let now = Instant::now();
        self.idle_until = None;
        if let Some(remaining) = self.backoff.remaining(now) {
            return OpenState::Backoff(remaining);
        }
        if self.device.is_some() {
            return OpenState::Ready;
        }
        let prefer_exclusive = self.exclusive.prefer_exclusive(now);
        match self.open_device(prefer_exclusive) {
            Ok(device) => {
                self.backoff.clear_deadline();
                let opened = OpenedDevice {
                    #[cfg(feature = "pulse-server")]
                    geometry: device.watermarks.geometry(),
                    #[cfg(feature = "pulse-server")]
                    water_floor: device.watermarks.water_floor(),
                    #[cfg(feature = "pulse-server")]
                    hw_latency_us: device.hardware_latency.as_micros() as u64,
                    #[cfg(feature = "pulse-server")]
                    observer: device.observer.clone(),
                };
                self.device = Some(device);
                OpenState::Opened(opened)
            }
            Err(error) => OpenState::Backoff(self.schedule_retry(now, &error)),
        }
    }

    fn open_device(&mut self, prefer_exclusive: bool) -> Result<Device, String> {
        if !prefer_exclusive {
            let device = self.open_float_or_i16(false)?;
            self.exclusive.on_opened(device.device_id());
            return Ok(device);
        }

        if self.exclusive.preferred_initial_format(true) == ExclusiveFormatHint::I16 {
            return self.open_cached_i16_exclusive();
        }
        self.open_float_and_probe()
    }

    fn open_float_or_i16(&self, prefer_exclusive: bool) -> Result<Device, String> {
        Device::open::<f32>(self.rate, prefer_exclusive, Arc::clone(&self.wake)).or_else(
            |float_error| {
                Device::open::<i16>(self.rate, prefer_exclusive, Arc::clone(&self.wake)).map_err(
                    |int_error| {
                        format!("F32 open failed ({float_error}), I16 open failed ({int_error})")
                    },
                )
            },
        )
    }

    fn open_cached_i16_exclusive(&mut self) -> Result<Device, String> {
        match Device::open::<i16>(self.rate, true, Arc::clone(&self.wake)) {
            Ok(device) => {
                let device_id = device.device_id();
                if device.is_exclusive() {
                    self.exclusive
                        .record_format_hint(device_id, ExclusiveFormatHint::I16);
                    self.exclusive.on_opened(device_id);
                    return Ok(device);
                }
                // Route switched while idle to a Float or unseen device; release and probe Float.
                if self.exclusive.format_hint(device_id) != Some(ExclusiveFormatHint::I16) {
                    drop(device);
                    return self.open_float_and_probe();
                }
                self.exclusive.on_opened(device_id);
                Ok(device)
            }
            Err(int_error) => {
                let device = Device::open::<f32>(self.rate, false, Arc::clone(&self.wake))
                    .map_err(|float_error| {
                        format!("I16 open failed ({int_error}), F32 open failed ({float_error})")
                    })?;
                self.exclusive.on_opened(device.device_id());
                Ok(device)
            }
        }
    }

    fn open_float_and_probe(&mut self) -> Result<Device, String> {
        let device = match Device::open::<f32>(self.rate, true, Arc::clone(&self.wake)) {
            Ok(device) => device,
            Err(float_error) => {
                let fallback = Device::open::<i16>(self.rate, true, Arc::clone(&self.wake))
                    .map_err(|int_error| {
                        format!("F32 open failed ({float_error}), I16 open failed ({int_error})")
                    })?;
                if fallback.is_exclusive() {
                    self.exclusive
                        .record_format_hint(fallback.device_id(), ExclusiveFormatHint::I16);
                }
                self.exclusive.on_opened(fallback.device_id());
                return Ok(fallback);
            }
        };

        let device_id = device.device_id();
        if device.is_exclusive() {
            self.exclusive
                .record_format_hint(device_id, ExclusiveFormatHint::Float);
            self.exclusive.on_opened(device_id);
            return Ok(device);
        }

        let cached = self.exclusive.format_hint(device_id);
        if cached == Some(ExclusiveFormatHint::Float) {
            self.exclusive.on_opened(device_id);
            return Ok(device);
        }
        if cached.is_none() && device.hardware_format() == HardwareFormat::Float {
            self.exclusive
                .record_format_hint(device_id, ExclusiveFormatHint::Float);
            self.exclusive.on_opened(device_id);
            return Ok(device);
        }

        // Release the Shared f32 stream before probing i16 Exclusive so we do not contend with
        // ourselves on the same MMAP endpoint.
        drop(device);
        if let Ok(i16_device) = Device::open::<i16>(self.rate, true, Arc::clone(&self.wake)) {
            if i16_device.is_exclusive() {
                self.exclusive
                    .record_format_hint(i16_device.device_id(), ExclusiveFormatHint::I16);
                self.exclusive.on_opened(i16_device.device_id());
                return Ok(i16_device);
            }
            drop(i16_device);
        }

        let reopened = self.open_float_or_i16(false)?;
        if cached.is_none() {
            self.exclusive
                .record_format_hint(device_id, ExclusiveFormatHint::Float);
            self.exclusive
                .record_format_hint(reopened.device_id(), ExclusiveFormatHint::Float);
        }
        self.exclusive.on_opened(reopened.device_id());
        Ok(reopened)
    }

    /// Refills the SPSC ring according to hysteresis watermarks and starts the stream if needed.
    pub(crate) fn pump_device(
        &mut self,
        requested_usec: u64,
        force_refill: bool,
        render: impl FnMut(&mut [f32]),
    ) -> PumpResult {
        let now = Instant::now();
        let device = self
            .device
            .as_mut()
            .expect("ensure_open must succeed before pump_device");
        match device.pump(requested_usec, force_refill, render) {
            Ok(tick) => {
                // A start followed immediately by a disconnect still counts as one failed attempt.
                if device.played >= u64::from(self.rate) {
                    self.backoff.reset();
                }
                let _ = (tick.high_water, tick.water_floor, tick.hw_latency_us);
                PumpResult::Active {
                    wait: tick.wait,
                    #[cfg(feature = "pulse-server")]
                    high_water: tick.high_water,
                    #[cfg(feature = "pulse-server")]
                    water_floor: tick.water_floor,
                    #[cfg(feature = "pulse-server")]
                    hw_latency_us: tick.hw_latency_us,
                }
            }
            Err(DeviceError::Disconnected {
                code,
                played,
                device_id,
                exclusive,
            }) => {
                self.exclusive.on_disconnect(now, device_id, exclusive);
                if played >= u64::from(self.rate) {
                    self.device = None;
                    self.backoff.reset();
                    PumpResult::Retry(Duration::ZERO)
                } else {
                    PumpResult::Retry(
                        self.schedule_retry(now, &format!("Oboe stream disconnected ({code})")),
                    )
                }
            }
            Err(DeviceError::Failed(error)) => PumpResult::Retry(self.schedule_retry(now, &error)),
        }
    }

    fn schedule_retry(&mut self, now: Instant, reason: &str) -> Duration {
        self.device = None;
        let (delay, first_failure) = self.backoff.schedule(now);
        if first_failure {
            let _ = writeln!(
                std::io::stderr().lock(),
                "asl audio output failed ({reason}); retrying with bounded backoff"
            );
        }
        delay
    }

    #[cfg(test)]
    pub(crate) fn latency_micros(&self) -> u64 {
        self.device
            .as_ref()
            .map_or(0, |device| device.latency(self.rate).as_micros() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_wake_via_eventfd_with_adpf_and_zero_tail_underruns() {
        let wake = Arc::new(WakeEvent::new().expect("create eventfd"));
        let mut playback = Playback::new(48_000, Arc::clone(&wake));
        let mut generated = 0usize;
        let mut phase: f32 = 0.0;
        let mut wakeups = 0usize;
        let deadline = Instant::now() + Duration::from_secs(3);

        while playback.device.as_ref().map_or(0, |d| d.played) < 9600 {
            wake.clear_signal();
            let wait = match playback.ensure_open() {
                OpenState::Opened(_) | OpenState::Ready => {
                    match playback.pump_device(8_000, false, |samples| {
                        for frame in samples.as_chunks_mut::<2>().0 {
                            frame.fill(phase.sin() * 0.015);
                            phase += std::f32::consts::TAU * 220.0 / 48_000.0;
                        }
                        generated += samples.len() / 2;
                    }) {
                        PumpResult::Active { wait, .. } | PumpResult::Retry(wait) => wait,
                    }
                }
                OpenState::Backoff(wait) => wait,
            };
            if wake.wait_timeout(wait.min(Duration::from_millis(200))) {
                wakeups += 1;
            }
            assert!(Instant::now() < deadline, "device did not consume PCM");
        }

        let device = playback.device.as_ref().expect("stream open");
        eprintln!(
            "oboe stream: exclusive={} mmap={} device_id={} hw_format={:?} device_rate={} hw_latency_us={}",
            device.is_exclusive(),
            device.is_mmap(),
            device.device_id(),
            device.hardware_format(),
            device.stream.get_device_sample_rate(),
            device.hardware_latency.as_micros(),
        );
        assert!(device.stream.is_performance_hint_enabled());
        assert!(device.stream.get_device_sample_rate() > 0);
        assert!(device.device_id() >= 0);
        assert!(generated >= 9600);
        assert!(wakeups > 0, "expected real Oboe callback eventfd wakeups");
        assert!(playback.latency_micros() > 0);

        // Drain the tail and confirm draining never increments underrun count.
        let underruns_before_drain = device.state.underruns.load(Ordering::Relaxed);
        let drain_wait = playback
            .stop_or_drain(false)
            .expect("tail drain should wait for queued frames");
        std::thread::sleep(drain_wait);
        let underruns_after_drain = playback
            .device
            .as_ref()
            .expect("still open until drain completes")
            .state
            .underruns
            .load(Ordering::Relaxed);
        assert_eq!(underruns_after_drain, underruns_before_drain);

        assert!(playback.stop_or_drain(false).is_none());
        assert_eq!(playback.latency_micros(), 0);
    }
}
