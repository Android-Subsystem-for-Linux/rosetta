use crate::{
    policy::{BurstGeometry, RetryBackoff, WatermarkState, frames_to_usec},
    ring,
    wake::WakeEvent,
};
use oboe::{
    AudioOutputCallback, AudioOutputStream, AudioOutputStreamSafe, AudioStreamBase,
    AudioStreamBuilder, AudioStreamSafe, ContentType, DataCallbackResult, Error, IsFormat,
    PerformanceMode, SampleRateConversionQuality, SharingMode, Stereo, Usage,
};
use std::{
    cell::UnsafeCell,
    io::Write,
    marker::PhantomData,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) const MAX_TAIL: Duration = Duration::from_millis(500);
const STALL_TIMEOUT: Duration = Duration::from_secs(1);
const MIN_WATCHDOG_WAIT: Duration = Duration::from_millis(10);
const LATENCY_INTERVAL: Duration = Duration::from_millis(50);
const XRUN_WARMUP_CALLBACKS: u64 = 8;

/// Encapsulates Oboe's single-thread, non-reentrant data callback ownership of `ring::Consumer`.
struct CallbackConsumer {
    consumer: UnsafeCell<Option<ring::Consumer>>,
    initialized: AtomicBool,
}

// SAFETY: `init` runs once on the opening thread before `stream.start()` begins callbacks,
// published via `initialized` (`Release`/`Acquire`). Thereafter only Oboe's serialized data
// callback thread calls `with_mut`, and `Device` closes `stream` before `CallbackState` drops.
unsafe impl Sync for CallbackConsumer {}

impl CallbackConsumer {
    fn new() -> Self {
        Self {
            consumer: UnsafeCell::new(None),
            initialized: AtomicBool::new(false),
        }
    }

    /// # Safety
    /// Must be called at most once before the Oboe stream starts and while no callback can run.
    unsafe fn init(&self, consumer: ring::Consumer) {
        // SAFETY: Caller guarantees exclusive access prior to starting Oboe callbacks.
        unsafe {
            *self.consumer.get() = Some(consumer);
        }
        self.initialized.store(true, Ordering::Release);
    }

    /// # Safety
    /// Must only be called from Oboe's serialized, non-reentrant `on_audio_ready` callback.
    unsafe fn with_mut<R>(&self, f: impl FnOnce(&mut ring::Consumer) -> R) -> Option<R> {
        if !self.initialized.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: `Acquire` pairs with `init`'s `Release`, and Oboe serializes data callbacks.
        unsafe { (*self.consumer.get()).as_mut().map(f) }
    }
}

struct CallbackState {
    consumer: CallbackConsumer,
    wake: Arc<WakeEvent>,
    low_water: AtomicUsize,
    draining: AtomicBool,
    callbacks: AtomicU64,
    played: AtomicU64,
    underruns: AtomicU64,
    error: AtomicI32,
}

struct Callback<T> {
    state: Arc<CallbackState>,
    sample: PhantomData<T>,
}

impl<T: ring::Sample + IsFormat> AudioOutputCallback for Callback<T> {
    type FrameType = (T, Stereo);

    fn on_audio_ready(
        &self,
        _: &mut dyn AudioOutputStreamSafe,
        output: &mut [(T, T)],
    ) -> DataCallbackResult {
        // SAFETY: Oboe invokes `on_audio_ready` serially on one real-time callback thread after
        // `Device::open` initialized `consumer`.
        let Some((filled, remaining)) = (unsafe {
            self.state
                .consumer
                .with_mut(|consumer| consumer.read(output))
        }) else {
            output.fill((T::default(), T::default()));
            return DataCallbackResult::Stop;
        };
        if !self.state.draining.load(Ordering::Acquire) {
            if filled < output.len() {
                self.state.underruns.fetch_add(1, Ordering::Relaxed);
            }
            if remaining <= self.state.low_water.load(Ordering::Acquire) {
                self.state.wake.signal();
            }
        }
        self.state.callbacks.fetch_add(1, Ordering::Relaxed);
        self.state
            .played
            .fetch_add(output.len() as u64, Ordering::Relaxed);
        DataCallbackResult::Continue
    }

    fn on_error_after_close(&self, _: &mut dyn AudioOutputStreamSafe, error: Error) {
        self.state.error.store(error as i32, Ordering::Release);
        self.state.wake.signal();
    }
}

/// Monotonic AAudio buffer tuner aligned with Google Oboe `LatencyTuner`: warms up across the
/// initial callbacks, bumps by `+raw_burst` on new XRuns, and never shrinks while playing.
struct XRunTuner {
    raw_burst: i32,
    max_buffer: i32,
    baseline: Option<(i32, i32)>,
}

impl XRunTuner {
    fn new(raw_burst: i32, buffer_capacity: i32) -> Self {
        let cap = buffer_capacity.max(raw_burst);
        let max_buffer = cap.min(raw_burst.saturating_mul(8)).max(raw_burst);
        Self {
            raw_burst,
            max_buffer,
            baseline: None,
        }
    }

    fn update(&mut self, stream: &mut dyn AudioOutputStream, callbacks_seen: u64) {
        if callbacks_seen < XRUN_WARMUP_CALLBACKS || !stream.is_xrun_count_supported() {
            return;
        }
        let Ok(xruns) = stream.get_xrun_count() else {
            return;
        };
        match &mut self.baseline {
            None => {
                let current = stream.get_buffer_size_in_frames().max(self.raw_burst);
                self.baseline = Some((xruns, current));
            }
            Some((last_xruns, current_buffer)) => {
                if xruns > *last_xruns {
                    let target = current_buffer
                        .saturating_add(self.raw_burst)
                        .min(self.max_buffer);
                    if target > *current_buffer
                        && let Ok(actual) = stream.set_buffer_size_in_frames(target)
                    {
                        *current_buffer = actual.max(*current_buffer);
                    }
                    *last_xruns = xruns;
                }
            }
        }
    }
}

enum DeviceError {
    Disconnected { code: i32, played: u64 },
    Failed(String),
}

struct DeviceTick {
    wait: Duration,
    high_water: usize,
    water_floor: usize,
    hw_latency_us: u64,
}

struct Device {
    // Drop `stream` first so Oboe closes and joins callbacks before `producer`/`state` drop.
    stream: Box<dyn AudioOutputStream>,
    producer: ring::Producer,
    observer: ring::Observer,
    state: Arc<CallbackState>,
    watermarks: WatermarkState,
    xrun_tuner: XRunTuner,
    period: Duration,
    hardware_latency: Duration,
    last_latency: Instant,
    last_progress: Instant,
    played: u64,
    underruns: u64,
    started: bool,
}

impl Device {
    fn open<T: ring::Sample + IsFormat>(rate: u32, wake: Arc<WakeEvent>) -> Result<Self, String> {
        let state = Arc::new(CallbackState {
            consumer: CallbackConsumer::new(),
            wake,
            low_water: AtomicUsize::new(0),
            draining: AtomicBool::new(false),
            callbacks: AtomicU64::new(0),
            played: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            error: AtomicI32::new(0),
        });
        // Oboe initializes AAudioLoader's process-wide function pointers during open,
        // and temporarily changes the process-wide MMAP policy for device quirks.
        static OPEN: Mutex<()> = Mutex::new(());
        let opening = OPEN.lock().map_err(|_| "Oboe device-open mutex poisoned")?;
        let mut stream = AudioStreamBuilder::default()
            .set_stereo()
            .set_format::<T>()
            .set_sample_rate(rate as i32)
            .set_usage(Usage::Media)
            .set_content_type(ContentType::Music)
            .set_sharing_mode(SharingMode::Shared)
            .set_performance_mode(PerformanceMode::LowLatency)
            .set_format_conversion_allowed(true)
            .set_sample_rate_conversion_quality(SampleRateConversionQuality::Medium)
            .set_callback(Callback {
                state: Arc::clone(&state),
                sample: PhantomData,
            })
            .open_stream()
            .map_err(|error| error.to_string())?;
        drop(opening);

        stream.set_performance_hint_enabled(true);
        let actual_rate = stream.get_sample_rate();
        let raw_burst = stream.get_frames_per_burst();
        if actual_rate <= 0 || actual_rate as u32 != rate || raw_burst <= 0 {
            return Err(format!(
                "invalid stream configuration: requested {rate} Hz, opened {actual_rate} Hz, burst {raw_burst}"
            ));
        }
        let child_rate = u32::try_from(stream.get_device_sample_rate()).unwrap_or(0);
        let geometry = BurstGeometry::new(rate, child_rate, raw_burst as usize)?;
        let (producer, consumer, observer) = ring::channel(geometry.capacity);
        state.low_water.store(geometry.min_water, Ordering::Release);
        // SAFETY: `stream` has not been started yet, so no data callback can overlap `init`.
        unsafe {
            state.consumer.init(consumer);
        }
        let buffer = stream
            .set_buffer_size_in_frames(raw_burst.saturating_mul(2))
            .unwrap_or_else(|_| stream.get_buffer_size_in_frames());
        let buffer_capacity = stream.get_buffer_capacity_in_frames();
        let device_rate = if child_rate > 0 { child_rate } else { rate };
        let now = Instant::now();
        Ok(Self {
            stream: Box::new(stream),
            producer,
            observer,
            state,
            watermarks: WatermarkState::new(geometry, now),
            xrun_tuner: XRunTuner::new(raw_burst, buffer_capacity),
            period: geometry.period(),
            hardware_latency: Duration::from_secs_f64(
                f64::from(buffer.max(raw_burst)) / f64::from(device_rate),
            ),
            last_latency: now,
            last_progress: now,
            played: 0,
            underruns: 0,
            started: false,
        })
    }

    fn check_health(&mut self, now: Instant) -> Result<(), DeviceError> {
        let error = self.state.error.load(Ordering::Acquire);
        if error != 0 {
            if error == Error::Disconnected as i32 {
                return Err(DeviceError::Disconnected {
                    code: error,
                    played: self.played,
                });
            }
            return Err(DeviceError::Failed(format!(
                "Oboe stream failed with status {error}"
            )));
        }
        let played = self.state.played.load(Ordering::Relaxed);
        if played != self.played {
            self.played = played;
            self.last_progress = now;
        } else if self.started && now.duration_since(self.last_progress) >= STALL_TIMEOUT {
            return Err(DeviceError::Failed(format!(
                "Oboe callbacks stalled after {played} frames"
            )));
        }
        Ok(())
    }

    fn pump(
        &mut self,
        requested_usec: u64,
        render: impl FnMut(&mut [f32]),
    ) -> Result<DeviceTick, DeviceError> {
        let now = Instant::now();
        let was_draining = self.state.draining.swap(false, Ordering::SeqCst);
        self.check_health(now)?;

        let underruns = self.state.underruns.load(Ordering::Relaxed);
        if underruns != self.underruns {
            self.watermarks.on_underrun(now);
            self.underruns = underruns;
        } else {
            self.watermarks.maybe_decay(now);
        }

        let (high_water, low_water) = self.watermarks.targets(requested_usec);
        self.state.low_water.store(low_water, Ordering::Release);

        let queued = self.producer.queued();
        if !self.started || was_draining || queued <= low_water {
            let needed = high_water.saturating_sub(queued);
            if needed > 0 {
                self.producer.write_with(needed, render);
            }
        }

        if !self.started {
            self.stream
                .start()
                .map_err(|error| DeviceError::Failed(error.to_string()))?;
            self.started = true;
            self.last_progress = Instant::now();
        }

        if now.duration_since(self.last_latency) >= LATENCY_INTERVAL {
            if let Ok(ms) = self.stream.calculate_latency_millis()
                && let Ok(delay) = Duration::try_from_secs_f64(ms / 1000.0)
            {
                self.hardware_latency = delay;
            }
            self.xrun_tuner.update(
                self.stream.as_mut(),
                self.state.callbacks.load(Ordering::Relaxed),
            );
            self.last_latency = now;
        }

        let wait = STALL_TIMEOUT
            .saturating_sub(now.duration_since(self.last_progress))
            .max(MIN_WATCHDOG_WAIT);
        Ok(DeviceTick {
            wait,
            high_water,
            water_floor: self.watermarks.water_floor(),
            hw_latency_us: self.hardware_latency.as_micros() as u64,
        })
    }

    fn latency(&self, rate: u32) -> Duration {
        self.hardware_latency
            .saturating_add(Duration::from_micros(frames_to_usec(
                self.observer.queued(),
                rate,
            )))
    }
}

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
    backoff: RetryBackoff,
    idle_until: Option<Instant>,
}

impl Playback {
    pub(crate) fn new(logical_rate: u32, wake: Arc<WakeEvent>) -> Self {
        Self {
            rate: logical_rate,
            wake,
            device: None,
            backoff: RetryBackoff::default(),
            idle_until: None,
        }
    }

    /// Stops immediately when paused, or drains remaining queued audio when idle unless the
    /// underlying stream has already disconnected.
    pub(crate) fn stop_or_drain(&mut self, paused: bool) -> Option<Duration> {
        let now = Instant::now();
        self.backoff.reset();
        if !paused && let Some(device) = &self.device {
            if device.state.error.load(Ordering::Acquire) != 0 {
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
    /// sink's dynamic latency range and `max_request`.
    pub(crate) fn ensure_open(&mut self) -> OpenState {
        let now = Instant::now();
        self.idle_until = None;
        if let Some(remaining) = self.backoff.remaining(now) {
            return OpenState::Backoff(remaining);
        }
        if self.device.is_some() {
            return OpenState::Ready;
        }
        let device =
            Device::open::<f32>(self.rate, Arc::clone(&self.wake)).or_else(|float_error| {
                Device::open::<i16>(self.rate, Arc::clone(&self.wake)).map_err(|int_error| {
                    format!("F32 open failed ({float_error}), I16 open failed ({int_error})")
                })
            });
        match device {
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

    /// Refills the SPSC ring according to hysteresis watermarks and starts the stream if needed.
    pub(crate) fn pump_device(
        &mut self,
        requested_usec: u64,
        render: impl FnMut(&mut [f32]),
    ) -> PumpResult {
        let now = Instant::now();
        let device = self
            .device
            .as_mut()
            .expect("ensure_open must succeed before pump_device");
        match device.pump(requested_usec, render) {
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
            Err(DeviceError::Disconnected { code, played }) => {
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
                "rosetta audio output failed ({reason}); retrying with bounded backoff"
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
                    match playback.pump_device(8_000, |samples| {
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
        assert!(device.stream.is_performance_hint_enabled());
        assert!(device.stream.get_device_sample_rate() > 0);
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
