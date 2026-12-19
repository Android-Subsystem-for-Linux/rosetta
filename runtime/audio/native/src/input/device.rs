use crate::{
    capture_ring,
    policy::{
        BurstGeometry, capture_max_buffered_frames, capture_wake_frames, filter_hardware_latency,
    },
    wake::WakeEvent,
};
use asl_oboe::{self as oboe, InputCallbackHandler, SampleFormat, Stream};
use std::{
    cell::UnsafeCell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const STALL_TIMEOUT: Duration = Duration::from_secs(1);
const MIN_WATCHDOG_WAIT: Duration = Duration::from_millis(10);
const LATENCY_INTERVAL: Duration = Duration::from_millis(50);
const LATENCY_WARMUP_START_CALLBACKS: u64 = 8;
const LATENCY_WARMUP_LIMIT_CALLBACKS: u64 = 32;

/// Encapsulates Oboe's single-thread, non-reentrant input callback ownership of
/// `capture_ring::Producer`.
struct CallbackProducer {
    producer: UnsafeCell<Option<capture_ring::Producer>>,
    initialized: AtomicBool,
}

// SAFETY: `init` runs once on the opening thread before `stream.start()` begins callbacks,
// published via `initialized` (`Release`/`Acquire`). Thereafter only Oboe's serialized data
// callback thread calls `with_mut`, and `InputDevice` closes `stream` before `CallbackState` drops.
unsafe impl Sync for CallbackProducer {}

impl CallbackProducer {
    fn new() -> Self {
        Self {
            producer: UnsafeCell::new(None),
            initialized: AtomicBool::new(false),
        }
    }

    /// # Safety
    /// Must be called at most once before the Oboe stream starts and while no callback can run.
    unsafe fn init(&self, producer: capture_ring::Producer) {
        // SAFETY: Caller guarantees exclusive access prior to starting Oboe callbacks.
        unsafe {
            *self.producer.get() = Some(producer);
        }
        self.initialized.store(true, Ordering::Release);
    }

    /// # Safety
    /// Must only be called from Oboe's serialized, non-reentrant `on_audio_ready` callback.
    unsafe fn with_mut<R>(&self, f: impl FnOnce(&mut capture_ring::Producer) -> R) -> Option<R> {
        if !self.initialized.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: `Acquire` pairs with `init`'s `Release`, and Oboe serializes data callbacks.
        unsafe { (*self.producer.get()).as_mut().map(f) }
    }
}

struct CallbackState {
    producer: CallbackProducer,
    wake: Arc<WakeEvent>,
    wake_frames: AtomicUsize,
    callbacks: AtomicU64,
    captured: AtomicU64,
    error: AtomicI32,
}

struct InputCallback {
    state: Arc<CallbackState>,
}

impl InputCallback {
    fn record_callback(&self, total_frames: usize, written: usize, queued: usize) {
        if queued >= self.state.wake_frames.load(Ordering::Acquire) || written < total_frames {
            self.state.wake.signal();
        }
        self.state.callbacks.fetch_add(1, Ordering::Relaxed);
        self.state
            .captured
            .fetch_add(total_frames as u64, Ordering::Relaxed);
    }
}

impl InputCallbackHandler for InputCallback {
    fn on_audio_ready_f32(&self, input: &[f32], channels: usize) -> bool {
        // SAFETY: Oboe invokes `onAudioReady` serially on one real-time callback thread after
        // `InputDevice::open` initialized `producer`.
        let Some((written, queued)) = (unsafe {
            self.state
                .producer
                .with_mut(|producer| producer.push_f32(input, channels))
        }) else {
            return false;
        };
        let total_frames = input.len().checked_div(channels).unwrap_or(0);
        self.record_callback(total_frames, written, queued);
        true
    }

    fn on_audio_ready_i16(&self, input: &[i16], channels: usize) -> bool {
        // SAFETY: Oboe invokes `onAudioReady` serially on one real-time callback thread after
        // `InputDevice::open` initialized `producer`.
        let Some((written, queued)) = (unsafe {
            self.state
                .producer
                .with_mut(|producer| producer.push_i16(input, channels))
        }) else {
            return false;
        };
        let total_frames = input.len().checked_div(channels).unwrap_or(0);
        self.record_callback(total_frames, written, queued);
        true
    }

    fn on_error_after_close(&self, error_code: i32) {
        self.state.error.store(error_code, Ordering::Release);
        self.state.wake.signal();
    }
}

pub(super) enum InputDeviceError {
    Disconnected { code: i32, captured: u64 },
    Failed(String),
}

pub(super) struct InputDeviceTick {
    pub(super) wait: Duration,
    pub(super) hw_latency_us: u64,
}

pub(super) struct InputDevice {
    // Drop `stream` first so Oboe closes and joins callbacks before `consumer`/`state` drop.
    stream: Stream,
    consumer: capture_ring::Consumer,
    pub(super) observer: capture_ring::Observer,
    state: Arc<CallbackState>,
    pub(super) geometry: BurstGeometry,
    period: Duration,
    pub(super) hardware_latency: Duration,
    hw_latency_calibrated: bool,
    last_latency: Instant,
    last_progress: Instant,
    pub(super) captured: u64,
    started: bool,
}

impl InputDevice {
    pub(super) fn open<T: SampleFormat>(rate: u32, wake: Arc<WakeEvent>) -> Result<Self, String> {
        let state = Arc::new(CallbackState {
            producer: CallbackProducer::new(),
            wake,
            wake_frames: AtomicUsize::new(1),
            callbacks: AtomicU64::new(0),
            captured: AtomicU64::new(0),
            error: AtomicI32::new(0),
        });
        let mut stream = Stream::open_input::<T>(
            rate as i32,
            InputCallback {
                state: Arc::clone(&state),
            },
        )?;
        stream.set_performance_hint_enabled(true);
        let actual_rate = stream.get_sample_rate();
        let raw_burst = stream.get_frames_per_burst();
        let channels = stream.get_channel_count();
        if actual_rate <= 0 || actual_rate as u32 != rate || raw_burst <= 0 || channels <= 0 {
            return Err(format!(
                "invalid input stream configuration: requested {rate} Hz, opened {actual_rate} Hz, burst {raw_burst}, channels {channels}"
            ));
        }
        // Keep Oboe's maximum input buffer capacity (no `set_buffer_size_in_frames(2 * burst)` and
        // no `XRunTuner`) because input streams drain close to empty and larger FIFOs prevent drops.
        let child_rate = u32::try_from(stream.get_device_sample_rate()).unwrap_or(0);
        let geometry = BurstGeometry::new(rate, child_rate, raw_burst as usize)?;
        let (producer, consumer, observer) = capture_ring::channel(geometry.capacity);
        state
            .wake_frames
            .store(geometry.effective_burst, Ordering::Release);
        // SAFETY: `stream` has not been started yet, so no data callback can overlap `init`.
        unsafe {
            state.producer.init(producer);
        }
        let device_rate = if child_rate > 0 { child_rate } else { rate };
        let now = Instant::now();
        Ok(Self {
            stream,
            consumer,
            observer,
            state,
            geometry,
            period: geometry.period(),
            hardware_latency: Duration::from_secs_f64(
                f64::from(raw_burst) / f64::from(device_rate),
            ),
            hw_latency_calibrated: false,
            last_latency: now,
            last_progress: now,
            captured: 0,
            started: false,
        })
    }

    fn check_health(&mut self, now: Instant) -> Result<(), InputDeviceError> {
        let error = self.state.error.load(Ordering::Acquire);
        if error != 0 {
            if error == oboe::error_disconnected_code() {
                return Err(InputDeviceError::Disconnected {
                    code: error,
                    captured: self.captured,
                });
            }
            return Err(InputDeviceError::Failed(format!(
                "Oboe input stream failed with status {error}"
            )));
        }
        let captured = self.state.captured.load(Ordering::Relaxed);
        if captured != self.captured {
            self.captured = captured;
            self.last_progress = now;
        } else if self.started && now.duration_since(self.last_progress) >= STALL_TIMEOUT {
            return Err(InputDeviceError::Failed(format!(
                "Oboe input callbacks stalled after {captured} frames"
            )));
        }
        Ok(())
    }

    pub(super) fn pump(
        &mut self,
        requested_usec: u64,
        mut consume: impl FnMut(&mut capture_ring::Consumer),
    ) -> Result<InputDeviceTick, InputDeviceError> {
        let now = Instant::now();
        self.check_health(now)?;

        let wake_frames = capture_wake_frames(requested_usec, self.geometry);
        self.state.wake_frames.store(wake_frames, Ordering::Release);

        if !self.started {
            self.stream.start().map_err(InputDeviceError::Failed)?;
            self.started = true;
            self.last_progress = Instant::now();
        }

        let max_buffered = capture_max_buffered_frames(requested_usec, wake_frames, self.geometry);
        let _ = self.consumer.skip_excess(max_buffered);
        consume(&mut self.consumer);

        let callbacks = self.state.callbacks.load(Ordering::Relaxed);
        let interval = if self.started
            && !self.hw_latency_calibrated
            && (LATENCY_WARMUP_START_CALLBACKS..LATENCY_WARMUP_LIMIT_CALLBACKS).contains(&callbacks)
        {
            self.period.saturating_mul(4).min(LATENCY_INTERVAL)
        } else {
            LATENCY_INTERVAL
        };
        if now.duration_since(self.last_latency) >= interval {
            if let Some(ms) = self.stream.calculate_latency_millis()
                && let Some(delay) = filter_hardware_latency(ms, self.period)
            {
                self.hardware_latency = delay;
                self.hw_latency_calibrated = true;
            }
            self.last_latency = now;
        }

        let wait = STALL_TIMEOUT
            .saturating_sub(now.duration_since(self.last_progress))
            .max(MIN_WATCHDOG_WAIT);
        Ok(InputDeviceTick {
            wait,
            hw_latency_us: self.hardware_latency.as_micros() as u64,
        })
    }
}
