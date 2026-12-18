use crate::{
    policy::{BurstGeometry, WatermarkState, filter_hardware_latency, frames_to_usec},
    ring,
    wake::WakeEvent,
};
use asl_oboe::{self as oboe, CallbackHandler, HardwareFormat, SampleFormat, Stream};
use std::{
    cell::UnsafeCell,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const STALL_TIMEOUT: Duration = Duration::from_secs(1);
const MIN_WATCHDOG_WAIT: Duration = Duration::from_millis(10);
const LATENCY_INTERVAL: Duration = Duration::from_millis(50);
const XRUN_WARMUP_CALLBACKS: u64 = 8;
const LATENCY_WARMUP_LIMIT_CALLBACKS: u64 = 32;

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

pub(super) struct CallbackState {
    consumer: CallbackConsumer,
    wake: Arc<WakeEvent>,
    low_water: AtomicUsize,
    pub(super) draining: AtomicBool,
    callbacks: AtomicU64,
    played: AtomicU64,
    pub(super) underruns: AtomicU64,
    pub(super) error: AtomicI32,
}

struct Callback {
    state: Arc<CallbackState>,
}

impl Callback {
    fn render_frames<T: ring::Sample>(&self, output: &mut [[T; 2]]) -> bool {
        // SAFETY: Oboe invokes `onAudioReady` serially on one real-time callback thread after
        // `Device::open` initialized `consumer`.
        let Some((filled, remaining)) = (unsafe {
            self.state
                .consumer
                .with_mut(|consumer| consumer.read(output))
        }) else {
            output.fill([T::default(); 2]);
            return false;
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
        true
    }
}

impl CallbackHandler for Callback {
    fn on_audio_ready_f32(&self, output: &mut [[f32; 2]]) -> bool {
        self.render_frames(output)
    }

    fn on_audio_ready_i16(&self, output: &mut [[i16; 2]]) -> bool {
        self.render_frames(output)
    }

    fn on_error_after_close(&self, error_code: i32) {
        self.state.error.store(error_code, Ordering::Release);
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

    fn update(&mut self, stream: &mut Stream, callbacks_seen: u64) {
        if callbacks_seen < XRUN_WARMUP_CALLBACKS || !stream.is_xrun_count_supported() {
            return;
        }
        let Some(xruns) = stream.get_xrun_count() else {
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
                        && let Some(actual) = stream.set_buffer_size_in_frames(target)
                    {
                        *current_buffer = actual.max(*current_buffer);
                    }
                    *last_xruns = xruns;
                }
            }
        }
    }
}

pub(super) enum DeviceError {
    Disconnected {
        code: i32,
        played: u64,
        device_id: i32,
        exclusive: bool,
    },
    Failed(String),
}

pub(super) struct DeviceTick {
    pub(super) wait: Duration,
    pub(super) high_water: usize,
    pub(super) water_floor: usize,
    pub(super) hw_latency_us: u64,
}

pub(super) struct Device {
    // Drop `stream` first so Oboe closes and joins callbacks before `producer`/`state` drop.
    pub(super) stream: Stream,
    producer: ring::Producer,
    pub(super) observer: ring::Observer,
    pub(super) state: Arc<CallbackState>,
    pub(super) watermarks: WatermarkState,
    xrun_tuner: XRunTuner,
    pub(super) period: Duration,
    pub(super) hardware_latency: Duration,
    hw_latency_calibrated: bool,
    last_latency: Instant,
    last_progress: Instant,
    pub(super) played: u64,
    underruns: u64,
    device_id: i32,
    exclusive: bool,
    #[cfg(test)]
    mmap: bool,
    hardware_format: HardwareFormat,
    started: bool,
}

impl Device {
    pub(super) fn open<T: ring::Sample + SampleFormat>(
        rate: u32,
        prefer_exclusive: bool,
        wake: Arc<WakeEvent>,
    ) -> Result<Self, String> {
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
        // Oboe initializes AAudioLoader and AAudioExtensions process-wide function pointers during
        // open, and temporarily changes process-wide MMAP policy for device quirks.
        static OPEN: Mutex<()> = Mutex::new(());
        let opening = OPEN.lock().map_err(|_| "Oboe device-open mutex poisoned")?;
        let mut stream = Stream::open::<T>(
            rate as i32,
            prefer_exclusive,
            Callback {
                state: Arc::clone(&state),
            },
        )?;
        let mmap = stream.is_mmap_used();
        drop(opening);

        let exclusive = stream.is_exclusive();
        let device_id = stream.get_device_id();
        let hardware_format = stream.get_hardware_format();
        let _ = mmap;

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
        // Keep 2x raw burst for both Exclusive and Shared to satisfy AAudio double-buffering.
        let buffer = stream
            .set_buffer_size_in_frames(raw_burst.saturating_mul(2))
            .unwrap_or_else(|| stream.get_buffer_size_in_frames());
        let buffer_capacity = stream.get_buffer_capacity_in_frames();
        let device_rate = if child_rate > 0 { child_rate } else { rate };
        let now = Instant::now();
        Ok(Self {
            stream,
            producer,
            observer,
            state,
            watermarks: WatermarkState::new(geometry, now),
            xrun_tuner: XRunTuner::new(raw_burst, buffer_capacity),
            period: geometry.period(),
            hardware_latency: Duration::from_secs_f64(
                f64::from(buffer.max(raw_burst)) / f64::from(device_rate),
            ),
            hw_latency_calibrated: false,
            last_latency: now,
            last_progress: now,
            played: 0,
            underruns: 0,
            device_id,
            exclusive,
            #[cfg(test)]
            mmap,
            hardware_format,
            started: false,
        })
    }

    pub(super) fn device_id(&self) -> i32 {
        self.device_id
    }

    pub(super) fn is_exclusive(&self) -> bool {
        self.exclusive
    }

    #[cfg(test)]
    pub(super) fn is_mmap(&self) -> bool {
        self.mmap
    }

    pub(super) fn hardware_format(&self) -> HardwareFormat {
        self.hardware_format
    }

    #[cfg(feature = "pulse-server")]
    pub(super) fn can_rewind(&self) -> bool {
        self.started
            && self.state.error.load(Ordering::Acquire) == 0
            && !self.state.draining.load(Ordering::Acquire)
    }

    #[cfg(feature = "pulse-server")]
    pub(super) fn rewind(&mut self, max_frames: usize) -> usize {
        self.producer
            .rewind(max_frames, self.watermarks.water_floor())
    }

    fn check_health(&mut self, now: Instant) -> Result<(), DeviceError> {
        let error = self.state.error.load(Ordering::Acquire);
        if error != 0 {
            if error == oboe::error_disconnected_code() {
                return Err(DeviceError::Disconnected {
                    code: error,
                    played: self.played,
                    device_id: self.device_id,
                    exclusive: self.exclusive,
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

    pub(super) fn pump(
        &mut self,
        requested_usec: u64,
        force_refill: bool,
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
        if !self.started || was_draining || force_refill || queued <= low_water {
            let needed = high_water.saturating_sub(queued);
            if needed > 0 {
                self.producer.write_with(needed, render);
            }
        }

        if !self.started {
            self.stream.start().map_err(DeviceError::Failed)?;
            self.started = true;
            self.last_progress = Instant::now();
        }

        let callbacks = self.state.callbacks.load(Ordering::Relaxed);
        let interval = if self.started
            && !self.hw_latency_calibrated
            && (XRUN_WARMUP_CALLBACKS..LATENCY_WARMUP_LIMIT_CALLBACKS).contains(&callbacks)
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
            self.xrun_tuner.update(&mut self.stream, callbacks);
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

    pub(super) fn latency(&self, rate: u32) -> Duration {
        self.hardware_latency
            .saturating_add(Duration::from_micros(frames_to_usec(
                self.observer.queued(),
                rate,
            )))
    }
}
