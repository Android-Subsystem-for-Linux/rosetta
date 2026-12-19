mod device;

use crate::{
    capture_ring,
    policy::{BurstGeometry, RetryBackoff},
    wake::WakeEvent,
};
use device::{InputDevice, InputDeviceError};
use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) struct OpenedInput {
    pub(crate) geometry: BurstGeometry,
    pub(crate) hw_latency_us: u64,
    pub(crate) observer: capture_ring::Observer,
}

pub(crate) enum CaptureOpenState {
    Opened(OpenedInput),
    Ready,
    Backoff(Duration),
}

pub(crate) enum CapturePumpResult {
    Active { wait: Duration, hw_latency_us: u64 },
    Retry(Duration),
}

/// Owned exclusively by the `asl-source` I/O thread.
pub(crate) struct Capture {
    rate: u32,
    wake: Arc<WakeEvent>,
    device: Option<InputDevice>,
    backoff: RetryBackoff,
}

impl Capture {
    pub(crate) fn new(rate: u32, wake: Arc<WakeEvent>) -> Self {
        Self {
            rate,
            wake,
            device: None,
            backoff: RetryBackoff::default(),
        }
    }

    /// Immediately closes any open Oboe input stream (0 ms hardware close, zero tail drain).
    pub(crate) fn stop(&mut self) {
        self.backoff.reset();
        self.device = None;
    }

    /// Ensures an Oboe input stream is open before pumping captured PCM into PulseAudio.
    pub(crate) fn ensure_open(&mut self) -> CaptureOpenState {
        let now = Instant::now();
        if let Some(remaining) = self.backoff.remaining(now) {
            return CaptureOpenState::Backoff(remaining);
        }
        if self.device.is_some() {
            return CaptureOpenState::Ready;
        }
        match self.open_device() {
            Ok(device) => {
                self.backoff.clear_deadline();
                let opened = OpenedInput {
                    geometry: device.geometry,
                    hw_latency_us: device.hardware_latency.as_micros() as u64,
                    observer: device.observer.clone(),
                };
                self.device = Some(device);
                CaptureOpenState::Opened(opened)
            }
            Err(error) => CaptureOpenState::Backoff(self.schedule_retry(now, &error)),
        }
    }

    fn open_device(&self) -> Result<InputDevice, String> {
        InputDevice::open::<f32>(self.rate, Arc::clone(&self.wake)).or_else(|float_error| {
            InputDevice::open::<i16>(self.rate, Arc::clone(&self.wake)).map_err(|int_error| {
                format!(
                    "F32 input open failed ({float_error}), I16 input open failed ({int_error})"
                )
            })
        })
    }

    /// Pumps captured frames from the SPSC ring and tracks input stream health.
    pub(crate) fn pump_device(
        &mut self,
        requested_usec: u64,
        consume: impl FnMut(&mut capture_ring::Consumer),
    ) -> CapturePumpResult {
        let now = Instant::now();
        let device = self
            .device
            .as_mut()
            .expect("ensure_open must succeed before pump_device");
        match device.pump(requested_usec, consume) {
            Ok(tick) => {
                if device.captured >= u64::from(self.rate) {
                    self.backoff.reset();
                }
                CapturePumpResult::Active {
                    wait: tick.wait,
                    hw_latency_us: tick.hw_latency_us,
                }
            }
            Err(InputDeviceError::Disconnected { code, captured }) => {
                if captured >= u64::from(self.rate) {
                    self.device = None;
                    self.backoff.reset();
                    CapturePumpResult::Retry(Duration::ZERO)
                } else {
                    CapturePumpResult::Retry(
                        self.schedule_retry(now, &format!("Oboe input disconnected ({code})")),
                    )
                }
            }
            Err(InputDeviceError::Failed(error)) => {
                CapturePumpResult::Retry(self.schedule_retry(now, &error))
            }
        }
    }

    fn schedule_retry(&mut self, now: Instant, reason: &str) -> Duration {
        self.device = None;
        let (delay, first_failure) = self.backoff.schedule(now);
        if first_failure {
            let _ = writeln!(
                std::io::stderr().lock(),
                "asl audio input failed ({reason}); retrying with bounded backoff"
            );
        }
        delay
    }
}
