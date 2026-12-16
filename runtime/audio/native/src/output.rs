use crate::ring::Ring;
use oboe::{
    AudioOutputCallback, AudioOutputStream, AudioOutputStreamSafe, AudioStreamBase,
    AudioStreamBuilder, AudioStreamSafe, ContentType, DataCallbackResult, Error, IsFormat,
    PerformanceMode, SharingMode, Stereo, Usage,
};
use std::io::Write;
use std::marker::PhantomData;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicI32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

const MIN_CAPACITY: usize = 4096;
const MAX_CAPACITY: usize = 32768;
pub(crate) const MAX_TAIL: Duration = Duration::from_millis(500);
const STALL_TIMEOUT: Duration = Duration::from_secs(1);
const LATENCY_INTERVAL: Duration = Duration::from_millis(50);
const INITIAL_RETRY_DELAY: Duration = Duration::from_millis(50);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(2);

trait Sample: IsFormat + Copy + Default + Send + Sync + 'static {
    fn from_float(value: f32) -> Self;
}

impl Sample for f32 {
    fn from_float(value: f32) -> Self {
        value
    }
}

impl Sample for i16 {
    fn from_float(value: f32) -> Self {
        // Rust float-to-integer casts saturate at full scale.
        (value * 32768.).round() as i16
    }
}

struct CallbackState {
    pcm: OnceLock<Arc<Ring>>,
    played: AtomicU64,
    underruns: AtomicU64,
    error: AtomicI32,
}

struct Callback<T> {
    state: Arc<CallbackState>,
    sample: PhantomData<T>,
}

impl<T: Sample> AudioOutputCallback for Callback<T> {
    type FrameType = (T, Stereo);

    fn on_audio_ready(
        &self,
        _: &mut dyn AudioOutputStreamSafe,
        output: &mut [(T, T)],
    ) -> DataCallbackResult {
        let Some(pcm) = self.state.pcm.get() else {
            output.fill((T::default(), T::default()));
            return DataCallbackResult::Stop;
        };
        let filled = pcm.read(output, T::from_float);
        if filled < output.len() {
            self.state.underruns.fetch_add(1, Ordering::Relaxed);
        }
        self.state
            .played
            .fetch_add(output.len() as u64, Ordering::Relaxed);
        DataCallbackResult::Continue
    }

    fn on_error_after_close(&self, _: &mut dyn AudioOutputStreamSafe, error: Error) {
        self.state.error.store(error as i32, Ordering::Release);
    }
}

struct Device {
    pcm: Arc<Ring>,
    scratch: Box<[f32]>,
    stream: Box<dyn AudioOutputStream>,
    state: Arc<CallbackState>,
    burst: usize,
    water: usize,
    period: Duration,
    hardware_latency: Duration,
    last_latency: Instant,
    last_progress: Instant,
    last_adjustment: Instant,
    played: u64,
    underruns: u64,
    started: bool,
}

impl Device {
    fn open<T: Sample>(rate: u32) -> Result<Self, String> {
        let state = Arc::new(CallbackState {
            pcm: OnceLock::new(),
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
            .set_callback(Callback {
                state: Arc::clone(&state),
                sample: PhantomData,
            })
            .open_stream()
            .map_err(|error| error.to_string())?;
        drop(opening);
        let actual_rate = stream.get_sample_rate();
        let burst = stream.get_frames_per_burst();
        if actual_rate <= 0 || actual_rate as u32 != rate || burst <= 0 {
            return Err(format!(
                "invalid stream configuration: requested {rate} Hz, opened {actual_rate} Hz, burst {burst}"
            ));
        }
        if burst as usize > MAX_CAPACITY / 2 {
            return Err(format!(
                "device burst {burst} exceeds the bounded PCM queue"
            ));
        }
        let capacity = (burst as usize * 4)
            .next_power_of_two()
            .clamp(MIN_CAPACITY, MAX_CAPACITY);
        let pcm = Arc::new(Ring::new(capacity));
        state.pcm.get_or_init(|| Arc::clone(&pcm));
        let period = Duration::from_secs_f64(f64::from(burst) / f64::from(rate));
        let buffer = stream
            .set_buffer_size_in_frames(burst.saturating_mul(2))
            .unwrap_or_else(|_| stream.get_buffer_size_in_frames());
        let now = Instant::now();
        Ok(Self {
            pcm,
            scratch: vec![0.; capacity * 2].into_boxed_slice(),
            stream: Box::new(stream),
            state,
            burst: burst as usize,
            water: (burst as usize * 3).min(capacity),
            period,
            hardware_latency: Duration::from_secs_f64(
                f64::from(buffer.max(burst)) / f64::from(rate),
            ),
            last_latency: now,
            last_progress: now,
            last_adjustment: now,
            played: 0,
            underruns: 0,
            started: false,
        })
    }

    fn pump(&mut self, mut render: impl FnMut(&mut [f32])) -> Result<Duration, String> {
        let now = Instant::now();
        let error = self.state.error.load(Ordering::Acquire);
        if error != 0 {
            return Err(format!("Oboe stream disconnected with status {error}"));
        }
        let played = self.state.played.load(Ordering::Relaxed);
        if played != self.played {
            self.played = played;
            self.last_progress = now;
        } else if self.started && now.duration_since(self.last_progress) >= STALL_TIMEOUT {
            return Err(format!("Oboe callbacks stalled after {played} frames"));
        }
        let underruns = self.state.underruns.load(Ordering::Relaxed);
        if underruns != self.underruns {
            self.water = (self.water + self.burst).min(self.pcm.capacity());
            self.underruns = underruns;
            self.last_adjustment = now;
        } else if now.duration_since(self.last_adjustment) >= Duration::from_secs(5) {
            self.water = self
                .water
                .saturating_sub(self.burst)
                .max((self.burst * 2).min(self.pcm.capacity()));
            self.last_adjustment = now;
        }
        let needed = self.water.saturating_sub(self.pcm.queued());
        if needed > 0 {
            let samples = &mut self.scratch[..needed * 2];
            render(samples);
            self.pcm.write(samples);
        }
        if !self.started {
            self.stream.start().map_err(|error| error.to_string())?;
            self.started = true;
            self.last_progress = Instant::now();
        }
        if now.duration_since(self.last_latency) >= LATENCY_INTERVAL {
            if let Ok(ms) = self.stream.calculate_latency_millis()
                && let Ok(delay) = Duration::try_from_secs_f64(ms / 1000.)
            {
                self.hardware_latency = delay;
            }
            self.last_latency = now;
        }
        Ok(self.period)
    }

    fn latency(&self, rate: u32) -> Duration {
        self.hardware_latency
            .saturating_add(Duration::from_secs_f64(
                self.pcm.queued() as f64 / f64::from(rate),
            ))
    }
}

#[derive(Default)]
struct RetryBackoff {
    next_at: Option<Instant>,
    attempts: u32,
}

impl RetryBackoff {
    fn reset(&mut self) {
        self.next_at = None;
        self.attempts = 0;
    }

    fn clear_deadline(&mut self) {
        self.next_at = None;
    }

    fn remaining(&self, now: Instant) -> Option<Duration> {
        self.next_at
            .and_then(|at| at.checked_duration_since(now))
            .filter(|delay| !delay.is_zero())
    }

    fn schedule(&mut self, now: Instant) -> (Duration, bool) {
        let first_failure = self.attempts == 0;
        let shift = self.attempts.min(6);
        let delay = INITIAL_RETRY_DELAY
            .saturating_mul(1u32 << shift)
            .min(MAX_RETRY_DELAY);
        self.attempts = self.attempts.saturating_add(1);
        self.next_at = Some(now + delay);
        (delay, first_failure)
    }
}

/// Owned exclusively by the PA sink I/O thread.
pub(crate) struct Playback {
    rate: u32,
    device: Option<Device>,
    backoff: RetryBackoff,
    idle_until: Option<Instant>,
}

impl Playback {
    pub(crate) fn new(logical_rate: u32) -> Self {
        Self {
            rate: logical_rate,
            device: None,
            backoff: RetryBackoff::default(),
            idle_until: None,
        }
    }

    pub(crate) fn pump(
        &mut self,
        active: bool,
        paused: bool,
        render: impl FnMut(&mut [f32]),
    ) -> Option<Duration> {
        let now = Instant::now();
        if paused || !active {
            self.backoff.reset();
            if !paused && let Some(device) = &self.device {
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
            return None;
        }
        self.idle_until = None;
        if let Some(remaining) = self.backoff.remaining(now) {
            return Some(remaining);
        }
        if self.device.is_none() {
            let device = Device::open::<f32>(self.rate).or_else(|float_error| {
                Device::open::<i16>(self.rate).map_err(|int_error| {
                    format!("F32 open failed ({float_error}), I16 open failed ({int_error})")
                })
            });
            match device {
                Ok(device) => {
                    self.backoff.clear_deadline();
                    self.device = Some(device);
                }
                Err(error) => return Some(self.schedule_retry(now, &error)),
            }
        }
        let device = self.device.as_mut().expect("opened above");
        match device.pump(render) {
            Ok(wait) => {
                // A start followed immediately by a disconnect still counts as one failed attempt.
                if device.played >= u64::from(self.rate) {
                    self.backoff.reset();
                }
                Some(wait)
            }
            Err(error) => Some(self.schedule_retry(now, &error)),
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
    fn retry_backoff_grows_exponentially_caps_at_two_seconds_and_resets() {
        let mut backoff = RetryBackoff::default();
        let now = Instant::now();
        let expected_ms = [50, 100, 200, 400, 800, 1600, 2000, 2000, 2000];
        for (idx, ms) in expected_ms.into_iter().enumerate() {
            let (delay, first_failure) = backoff.schedule(now);
            assert_eq!(delay, Duration::from_millis(ms));
            assert_eq!(first_failure, idx == 0);
            assert_eq!(backoff.remaining(now), Some(delay));
            assert_eq!(backoff.remaining(now + delay), None);
        }

        backoff.reset();
        assert_eq!(backoff.remaining(now), None);
        let (delay, first_failure) = backoff.schedule(now);
        assert_eq!(delay, INITIAL_RETRY_DELAY);
        assert!(first_failure);
    }

    #[test]
    fn callbacks_consume_rendered_pcm_before_pause() {
        let mut playback = Playback::new(48_000);
        let mut generated = 0;
        let mut phase: f32 = 0.;
        let deadline = Instant::now() + Duration::from_secs(3);
        while playback.device.as_ref().map_or(0, |d| d.played) < 4800 {
            let delay = playback
                .pump(true, false, |samples| {
                    for frame in samples.as_chunks_mut::<2>().0 {
                        frame.fill(phase.sin() * 0.015);
                        phase += std::f32::consts::TAU * 220. / 48000.;
                    }
                    generated += samples.len() / 2;
                })
                .unwrap();
            std::thread::sleep(delay);
            assert!(Instant::now() < deadline, "device did not consume PCM");
        }
        assert!(generated >= 4800);
        assert!(playback.latency_micros() > 0);
        assert!(playback.pump(true, true, |_| unreachable!()).is_none());
        assert_eq!(playback.latency_micros(), 0);
    }
}
