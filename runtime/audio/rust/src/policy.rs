//! Pure scheduling, watermark, and duck-ramp policies shared between Android playback and host
//! unit tests.

mod device;

#[cfg(target_os = "android")]
pub(crate) use device::{
    ExclusiveFormatHint, ExclusivePolicy, RetryBackoff, filter_hardware_latency,
};

use std::time::{Duration, Instant};

pub(crate) const MIN_CAPACITY: usize = 4096;
pub(crate) const MAX_CAPACITY: usize = 32768;
pub(crate) const MAX_BATCH_FRAMES: usize = 3072; // 64 ms at 48 kHz
pub(crate) const SHARED_OUTPUT_MIN_LATENCY_US: u64 = 32_000; // 32 ms floor for Shared AudioFlinger output
pub(crate) const WATER_DECAY_INTERVAL: Duration = Duration::from_secs(5);

#[cfg(any(test, feature = "pulse-server"))]
pub(crate) const ABSOLUTE_MIN_LATENCY_US: u64 = 500;
#[cfg(any(test, feature = "pulse-server"))]
pub(crate) const ABSOLUTE_MAX_LATENCY_US: u64 = 10_000_000;
#[cfg(any(test, all(target_os = "android", feature = "pulse-server")))]
pub(crate) const DEFAULT_MIN_WATER: usize = 1536; // 32 ms at 48 kHz (matches SHARED_OUTPUT_MIN_LATENCY_US)
#[cfg(all(target_os = "android", feature = "pulse-server"))]
pub(crate) const DEFAULT_MAX_WATER: usize = MAX_BATCH_FRAMES;
#[cfg(any(test, feature = "pulse-server"))]
pub(crate) const DUCK_GAIN: f32 = 0.2;
#[cfg(any(test, feature = "pulse-server"))]
pub(crate) const DUCK_RAMP_FRAMES: usize = 480; // 10 ms at 48 kHz

pub(crate) fn frames_to_usec(frames: usize, rate: u32) -> u64 {
    if rate == 0 {
        return 0;
    }
    (frames as u64).saturating_mul(1_000_000) / u64::from(rate)
}

pub(crate) fn usec_to_frames(usec: u64, rate: u32) -> usize {
    if rate == 0 {
        return 0;
    }
    let frames = (u128::from(usec) * u128::from(rate)).div_ceil(1_000_000);
    usize::try_from(frames).unwrap_or(usize::MAX)
}

pub(crate) fn target_high_water(
    requested_usec: u64,
    rate: u32,
    min_water: usize,
    max_water: usize,
    water_floor: usize,
) -> usize {
    let target = if requested_usec == u64::MAX {
        max_water
    } else {
        usec_to_frames(requested_usec, rate).clamp(min_water, max_water)
    };
    target.max(water_floor).min(max_water)
}

/// Computes the capture wakeup watermark (in mono frames) from PulseAudio's requested source
/// latency, coalescing bursts for relaxed clients while staying responsive for low-latency ones.
#[cfg(any(test, feature = "pulse-server"))]
pub(crate) fn capture_wake_frames(requested_usec: u64, geometry: BurstGeometry) -> usize {
    let min_wake = geometry.effective_burst.max(1);
    let max_wake = geometry.max_water.max(min_wake);
    if requested_usec == u64::MAX {
        (max_wake / 2).max(min_wake)
    } else {
        (usec_to_frames(requested_usec, geometry.rate) / 2).clamp(min_wake, max_wake)
    }
}

/// Computes the maximum buffered capture frames retained before dropping stale oldest audio.
#[cfg(any(test, feature = "pulse-server"))]
pub(crate) fn capture_max_buffered_frames(
    requested_usec: u64,
    wake_frames: usize,
    geometry: BurstGeometry,
) -> usize {
    let floor = wake_frames
        .saturating_mul(2)
        .saturating_add(geometry.effective_burst)
        .max(geometry.min_water);
    let target = if requested_usec == u64::MAX {
        geometry.max_water
    } else {
        usec_to_frames(requested_usec, geometry.rate).saturating_add(geometry.effective_burst)
    };
    target.max(floor).min(geometry.capacity)
}

/// Unified ring capacity and watermark bounds derived from the logical rate, device child rate,
/// and hardware burst size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BurstGeometry {
    pub(crate) rate: u32,
    pub(crate) effective_burst: usize,
    pub(crate) capacity: usize,
    pub(crate) min_water: usize,
    pub(crate) max_water: usize,
}

impl BurstGeometry {
    pub(crate) fn new(rate: u32, child_rate: u32, raw_burst: usize) -> Result<Self, String> {
        if rate == 0 || raw_burst == 0 {
            return Err(format!(
                "invalid stream geometry: rate {rate} Hz, burst {raw_burst}"
            ));
        }
        let device_rate = if child_rate > 0 { child_rate } else { rate };
        let scaled = if device_rate != rate {
            let frames =
                (u128::from(raw_burst as u64) * u128::from(rate)).div_ceil(u128::from(device_rate));
            usize::try_from(frames).unwrap_or(usize::MAX)
        } else {
            raw_burst
        };
        let effective_burst = scaled.max(raw_burst);
        if effective_burst > MAX_CAPACITY / 2 {
            return Err(format!(
                "effective burst {effective_burst} (raw {raw_burst}, device {device_rate} Hz -> {rate} Hz) exceeds the bounded PCM queue"
            ));
        }
        let capacity = effective_burst
            .saturating_mul(4)
            .next_power_of_two()
            .clamp(MIN_CAPACITY, MAX_CAPACITY);
        let min_multiplier = if device_rate != rate { 3 } else { 2 };
        let min_water = effective_burst.saturating_mul(min_multiplier).min(capacity);
        let max_water = capacity
            .saturating_sub(effective_burst)
            .min(MAX_BATCH_FRAMES)
            .max(min_water)
            .min(capacity);
        Ok(Self {
            rate,
            effective_burst,
            capacity,
            min_water,
            max_water,
        })
    }

    /// Returns playback geometry adjusted for Oboe's active sharing mode.
    ///
    /// Exclusive MMAP output bypasses AudioFlinger and preserves the tight `2×burst` floor;
    /// Shared output traverses AudioFlinger's mixer (typically 20–50 ms total latency with higher
    /// scheduling jitter), so enforcing `SHARED_OUTPUT_MIN_LATENCY_US` prevents
    /// `PA_STREAM_ADJUST_LATENCY` clients from negotiating an under-provisioned 8 ms floor.
    pub(crate) fn for_playback(
        rate: u32,
        child_rate: u32,
        raw_burst: usize,
        exclusive: bool,
    ) -> Result<Self, String> {
        let mut geom = Self::new(rate, child_rate, raw_burst)?;
        if !exclusive {
            let burst = geom.effective_burst;
            let floor = usec_to_frames(SHARED_OUTPUT_MIN_LATENCY_US, rate)
                .div_ceil(burst)
                .saturating_mul(burst);
            geom.min_water = geom.min_water.max(floor).min(geom.max_water);
        }
        Ok(geom)
    }

    pub(crate) fn period(&self) -> Duration {
        Duration::from_secs_f64(self.effective_burst as f64 / f64::from(self.rate))
    }

    #[cfg(any(test, feature = "pulse-server"))]
    pub(crate) fn latency_range_usec(&self) -> (u64, u64) {
        let min_us = frames_to_usec(self.min_water, self.rate)
            .clamp(ABSOLUTE_MIN_LATENCY_US, ABSOLUTE_MAX_LATENCY_US);
        let max_us =
            frames_to_usec(self.max_water, self.rate).clamp(min_us, ABSOLUTE_MAX_LATENCY_US);
        (min_us, max_us)
    }
}

/// Hysteresis watermark controller combining underrun adaptation with dynamic PA requested latency.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WatermarkState {
    geometry: BurstGeometry,
    water_floor: usize,
    last_adjustment: Instant,
}

impl WatermarkState {
    pub(crate) fn new(geometry: BurstGeometry, now: Instant) -> Self {
        Self {
            geometry,
            water_floor: geometry.min_water,
            last_adjustment: now,
        }
    }

    #[cfg(all(target_os = "android", feature = "pulse-server"))]
    pub(crate) fn geometry(&self) -> BurstGeometry {
        self.geometry
    }

    pub(crate) fn water_floor(&self) -> usize {
        self.water_floor
    }

    pub(crate) fn on_underrun(&mut self, now: Instant) {
        self.water_floor = self
            .water_floor
            .saturating_add(self.geometry.effective_burst)
            .min(self.geometry.max_water);
        self.last_adjustment = now;
    }

    pub(crate) fn maybe_decay(&mut self, now: Instant) {
        if now.duration_since(self.last_adjustment) >= WATER_DECAY_INTERVAL {
            self.water_floor = self
                .water_floor
                .saturating_sub(self.geometry.effective_burst)
                .max(self.geometry.min_water);
            self.last_adjustment = now;
        }
    }

    pub(crate) fn targets(&self, requested_usec: u64) -> (usize, usize) {
        let high_water = target_high_water(
            requested_usec,
            self.geometry.rate,
            self.geometry.min_water,
            self.geometry.max_water,
            self.water_floor,
        );
        let low_water = if high_water > self.water_floor {
            self.water_floor
        } else {
            high_water
                .saturating_sub(self.geometry.effective_burst)
                .max(self.geometry.effective_burst.min(high_water))
        };
        (high_water, low_water)
    }
}

/// Click-free 10 ms linear gain ramp between full volume (`1.0`) and `DUCK_GAIN` (`0.2`).
///
/// Uses an integer step counter so steady unity (`level == ramp_frames`) short-circuits with zero
/// floating-point overhead and endpoints never drift.
#[cfg(any(test, feature = "pulse-server"))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct DuckRamp {
    level: u32,
    target: u32,
    ramp_frames: u32,
    settled_frames: u32,
}

#[cfg(any(test, feature = "pulse-server"))]
impl Default for DuckRamp {
    fn default() -> Self {
        Self::new(DUCK_RAMP_FRAMES)
    }
}

#[cfg(any(test, feature = "pulse-server"))]
impl DuckRamp {
    pub(crate) fn new(ramp_frames: usize) -> Self {
        let frames = u32::try_from(ramp_frames.max(1)).unwrap_or(u32::MAX);
        Self {
            level: frames,
            target: frames,
            ramp_frames: frames,
            settled_frames: u32::MAX,
        }
    }

    pub(crate) fn set_ducked(&mut self, ducked: bool) {
        let next_target = if ducked { 0 } else { self.ramp_frames };
        if next_target != self.target {
            self.target = next_target;
            self.settled_frames = 0;
        }
    }

    pub(crate) fn reset(&mut self, ducked: bool) {
        let pos = if ducked { 0 } else { self.ramp_frames };
        self.level = pos;
        self.target = pos;
        self.settled_frames = u32::MAX;
    }

    /// Rewinds `frames` rendered under the current ramp target so re-rendered audio resumes
    /// smoothly without a gain step. Must be called before switching targets with `set_ducked`.
    pub(crate) fn rewind(&mut self, frames: usize) {
        let frames = u32::try_from(frames).unwrap_or(u32::MAX);
        if frames <= self.settled_frames {
            self.settled_frames -= frames;
            return;
        }
        let ramp_back = frames - self.settled_frames;
        self.settled_frames = 0;
        if self.target == 0 {
            self.level = self.level.saturating_add(ramp_back).min(self.ramp_frames);
        } else {
            self.level = self.level.saturating_sub(ramp_back);
        }
    }

    pub(crate) fn apply(&mut self, samples: &mut [f32]) {
        let frames = u32::try_from(samples.len() / 2).unwrap_or(u32::MAX);
        if self.level == self.ramp_frames && self.target == self.ramp_frames {
            self.settled_frames = self.settled_frames.saturating_add(frames);
            return;
        }
        if self.level == 0 && self.target == 0 {
            self.settled_frames = self.settled_frames.saturating_add(frames);
            for sample in samples {
                *sample *= DUCK_GAIN;
            }
            return;
        }
        let inv = (1.0 - DUCK_GAIN) / self.ramp_frames as f32;
        for frame in samples.as_chunks_mut::<2>().0 {
            if self.level < self.target {
                self.level += 1;
            } else if self.level > self.target {
                self.level -= 1;
            } else {
                self.settled_frames = self.settled_frames.saturating_add(1);
            }
            let gain = DUCK_GAIN + self.level as f32 * inv;
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_geometry_native_48k_matches_expected_range() {
        let geom = BurstGeometry::new(48_000, 48_000, 192).unwrap();
        assert_eq!(geom.effective_burst, 192);
        assert_eq!(geom.capacity, 4096);
        assert_eq!(geom.min_water, 384);
        assert_eq!(geom.max_water, 3072);
        assert_eq!(geom.period(), Duration::from_millis(4));
        assert_eq!(geom.latency_range_usec(), (8_000, 64_000));
    }

    #[test]
    fn burst_geometry_for_playback_enforces_shared_floor_without_touching_exclusive() {
        // Matches PulseAudio `DEFAULT_PROCESS_MSEC` (20 ms) threshold in `pulseaudio_shared_minreq.patch`.
        const PA_SHARED_MINREQ_THRESHOLD_US: u64 = 20_000;

        for (raw_burst, expected_min_water, expected_min_us) in [
            (96, 192, 4_000),
            (192, 384, 8_000),
            (240, 480, 10_000),
            (384, 768, 16_000),
        ] {
            let excl = BurstGeometry::for_playback(48_000, 48_000, raw_burst, true).unwrap();
            assert_eq!(excl.min_water, expected_min_water);
            assert_eq!(excl.latency_range_usec(), (expected_min_us, 64_000));
            assert!(excl.latency_range_usec().0 < PA_SHARED_MINREQ_THRESHOLD_US);
        }

        let shared = BurstGeometry::for_playback(48_000, 48_000, 192, false).unwrap();
        assert_eq!(shared.min_water, 1536);
        assert_eq!(shared.max_water, 3072);
        assert_eq!(shared.capacity, 4096);
        assert_eq!(shared.latency_range_usec(), (32_000, 64_000));
        assert!(shared.latency_range_usec().0 >= PA_SHARED_MINREQ_THRESHOLD_US);
        assert_eq!(
            frames_to_usec(DEFAULT_MIN_WATER, 48_000),
            SHARED_OUTPUT_MIN_LATENCY_US
        );

        // Shared 240-frame burst rounds up to a burst multiple >= 32 ms.
        let shared_240 = BurstGeometry::for_playback(48_000, 48_000, 240, false).unwrap();
        assert_eq!(shared_240.min_water, 1680);
        assert_eq!(shared_240.latency_range_usec(), (35_000, 64_000));
        assert!(shared_240.latency_range_usec().0 >= PA_SHARED_MINREQ_THRESHOLD_US);

        // Large HFP burst already exceeds 32 ms and must keep its higher min_water.
        let hfp_shared = BurstGeometry::for_playback(48_000, 8_000, 160, false).unwrap();
        assert_eq!(hfp_shared.min_water, 2880);
        assert_eq!(hfp_shared.max_water, 3072);
        assert!(hfp_shared.latency_range_usec().0 >= PA_SHARED_MINREQ_THRESHOLD_US);
    }

    #[test]
    fn burst_geometry_scales_44k1_and_8k_filter_streams() {
        let bt_a2dp = BurstGeometry::new(48_000, 44_100, 192).unwrap();
        assert_eq!(bt_a2dp.effective_burst, 209);
        assert_eq!(bt_a2dp.min_water, 627);
        assert_eq!(bt_a2dp.max_water, 3072);
        assert_eq!(bt_a2dp.capacity, 4096);

        let bt_hfp = BurstGeometry::new(48_000, 8_000, 160).unwrap();
        assert_eq!(bt_hfp.effective_burst, 960);
        assert_eq!(bt_hfp.capacity, 4096);
        assert_eq!(bt_hfp.min_water, 2880);
        assert_eq!(bt_hfp.max_water, 3072);

        let bt_hfp_large = BurstGeometry::new(48_000, 8_000, 320).unwrap();
        assert_eq!(bt_hfp_large.effective_burst, 1920);
        assert_eq!(bt_hfp_large.capacity, 8192);
        assert_eq!(bt_hfp_large.min_water, 5760);
        assert_eq!(bt_hfp_large.max_water, 5760);
    }

    #[test]
    fn burst_geometry_handles_extreme_burst_and_clamps_pa_latency_assertions() {
        let max_allowed = BurstGeometry::new(48_000, 48_000, MAX_CAPACITY / 2).unwrap();
        assert_eq!(max_allowed.capacity, MAX_CAPACITY);
        assert_eq!(max_allowed.min_water, MAX_CAPACITY);
        assert_eq!(max_allowed.max_water, MAX_CAPACITY);
        let (min_us, max_us) = max_allowed.latency_range_usec();
        assert!(min_us >= ABSOLUTE_MIN_LATENCY_US);
        assert!(max_us <= ABSOLUTE_MAX_LATENCY_US);
        assert!(min_us <= max_us);

        let tiny = BurstGeometry::new(48_000, 48_000, 4).unwrap();
        let (tiny_min, tiny_max) = tiny.latency_range_usec();
        assert_eq!(tiny_min, ABSOLUTE_MIN_LATENCY_US);
        assert!(tiny_min <= tiny_max);

        assert!(BurstGeometry::new(48_000, 48_000, MAX_CAPACITY / 2 + 1).is_err());
        assert!(BurstGeometry::new(48_000, 8_000, MAX_CAPACITY / 12 + 1).is_err());
    }

    #[test]
    fn watermark_hysteresis_and_underrun_recovery() {
        let geom = BurstGeometry::new(48_000, 48_000, 192).unwrap();
        let start = Instant::now();
        let mut state = WatermarkState::new(geom, start);

        // Unconstrained request (2000 ms client): batch to 64 ms, wake at 8 ms.
        assert_eq!(state.targets(u64::MAX), (3072, 384));
        // Low-latency request (8 ms): high=384, low=192.
        assert_eq!(state.targets(8_000), (384, 192));
        // Mid-latency request (12 ms): high=576, low=384.
        assert_eq!(state.targets(12_000), (576, 384));

        // Underrun raises floor by +1 burst, capped strictly at max_water.
        state.on_underrun(start + Duration::from_secs(1));
        assert_eq!(state.water_floor(), 576);
        assert_eq!(state.targets(8_000), (576, 384));
        assert_eq!(state.targets(u64::MAX), (3072, 576));

        for step in 0..32 {
            state.on_underrun(start + Duration::from_secs(2 + step));
        }
        assert_eq!(state.water_floor(), geom.max_water);
        assert_eq!(state.targets(u64::MAX), (3072, 2880));

        // 5 s without underrun steps back down by 1 burst.
        state.maybe_decay(start + Duration::from_secs(33 + 4));
        assert_eq!(state.water_floor(), 3072);
        state.maybe_decay(start + Duration::from_secs(33 + 5));
        assert_eq!(state.water_floor(), 2880);
    }

    #[test]
    fn duck_ramp_is_smooth_across_split_segments_and_unity_passthrough() {
        let mut ramp = DuckRamp::new(4);
        let mut unity = [0.5f32; 8];
        ramp.apply(&mut unity);
        assert_eq!(unity, [0.5f32; 8]);

        // Ramp down over 4 frames split into two 2-frame segments (ring wrap).
        ramp.set_ducked(true);
        let mut seg1 = [1.0f32; 4];
        let mut seg2 = [1.0f32; 4];
        ramp.apply(&mut seg1);
        ramp.apply(&mut seg2);
        assert!((seg1[0] - 0.8).abs() < 1e-6);
        assert!((seg1[1] - 0.8).abs() < 1e-6);
        assert!((seg1[2] - 0.6).abs() < 1e-6);
        assert!((seg2[0] - 0.4).abs() < 1e-6);
        assert!((seg2[2] - 0.2).abs() < 1e-6);

        // Steady ducked state stays at 0.2.
        let mut steady = [1.0f32; 4];
        ramp.apply(&mut steady);
        assert!((steady[0] - DUCK_GAIN).abs() < 1e-6);
        assert!((steady[3] - DUCK_GAIN).abs() < 1e-6);

        // Ramp back up to 1.0 over 4 frames.
        ramp.set_ducked(false);
        let mut up = [1.0f32; 8];
        ramp.apply(&mut up);
        assert!((up[0] - 0.4).abs() < 1e-6);
        assert!((up[6] - 1.0).abs() < 1e-6);
        assert!((up[7] - 1.0).abs() < 1e-6);

        // Reset jumps immediately without ramping.
        ramp.reset(true);
        let mut immediate = [1.0f32; 4];
        ramp.apply(&mut immediate);
        assert!((immediate[0] - DUCK_GAIN).abs() < 1e-6);
    }

    #[test]
    fn duck_ramp_rewind_restores_mid_ramp_and_settled_tail_without_steps() {
        let mut ramp = DuckRamp::new(4);
        ramp.set_ducked(true);

        // Render 6 frames: 4 ramping (0.8, 0.6, 0.4, 0.2) + 2 settled at 0.2.
        let mut batch = [1.0f32; 12];
        ramp.apply(&mut batch);
        assert!((batch[6] - 0.2).abs() < 1e-6);
        assert!((batch[10] - 0.2).abs() < 1e-6);

        // Rewinding 4 frames drops the 2 settled frames plus 2 ramp frames, returning to level 2.
        ramp.rewind(4);
        let mut replay = [1.0f32; 4];
        ramp.apply(&mut replay);
        assert!((replay[0] - 0.4).abs() < 1e-6);
        assert!((replay[2] - 0.2).abs() < 1e-6);

        // Mid-ramp rewind before flipping direction continues smoothly from the un-rewound level.
        ramp.reset(false);
        ramp.set_ducked(true);
        let mut down = [1.0f32; 6]; // 3 frames: level 4 -> 1
        ramp.apply(&mut down);
        ramp.rewind(2); // undo 2 frames: level 1 -> 3
        ramp.set_ducked(false);
        let mut up = [1.0f32; 4]; // 2 frames: level 3 -> 4, then steady 4
        ramp.apply(&mut up);
        assert!((up[0] - 1.0).abs() < 1e-6);
        assert!((up[2] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn capture_watermarks_scale_with_requested_latency_and_cap_drift() {
        let geom = BurstGeometry::new(48_000, 48_000, 192).unwrap();

        // Low-latency 8 ms request wakes every burst (4 ms) and bounds drift at 12 ms.
        let low_wake = capture_wake_frames(8_000, geom);
        assert_eq!(low_wake, 192);
        assert_eq!(capture_max_buffered_frames(8_000, low_wake, geom), 576);

        // PipeWire 30 ms request coalesces ~15 ms bursts.
        let pw_wake = capture_wake_frames(30_000, geom);
        assert_eq!(pw_wake, 720);
        assert_eq!(capture_max_buffered_frames(30_000, pw_wake, geom), 1632);

        // Unconstrained client wakes at half of max_water (32 ms) and stays within ring capacity.
        let relaxed_wake = capture_wake_frames(u64::MAX, geom);
        assert_eq!(relaxed_wake, 1536);
        let relaxed_max = capture_max_buffered_frames(u64::MAX, relaxed_wake, geom);
        assert_eq!(relaxed_max, 3264);
        assert!(relaxed_max <= geom.capacity);
    }
}
