use super::{
    ffi::*,
    handles::{Pinned, RtPoll, ThreadMq, WakePollItem},
    sink_handles::{PaSinkHandle, SinkInputHooks},
};
use crate::{
    activity::{ActivitySender, FocusMode, FocusState, PlaybackActivity},
    output::{MAX_TAIL, OpenState, OpenedDevice, Playback, PumpResult},
    policy::{DEFAULT_MAX_WATER, DEFAULT_MIN_WATER, DuckRamp, frames_to_usec, target_high_water},
    ring,
    wake::WakeEvent,
};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    io::Write,
    mem::size_of_val,
    ptr::{self, NonNull},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

const RATE: u32 = 48_000;
const FRAME_BYTES: usize = 2 * size_of::<f32>();
// Start at the Shared floor before Oboe opens; Exclusive lowers it in `on_device_opened`.
const INITIAL_MIN_LATENCY_US: u64 = crate::policy::SHARED_OUTPUT_MIN_LATENCY_US;
const INITIAL_MAX_LATENCY_US: u64 = 64_000;
const OUTPUT_FAILED: i32 = pa_sink_message_PA_SINK_MESSAGE_MAX as i32;

#[derive(Clone, Copy)]
struct LatencyControl {
    min_water: usize,
    max_water: usize,
    water_floor: usize,
    high_water: usize,
    requested_us: u64,
    device_open: bool,
    in_device_open: bool,
}

impl Default for LatencyControl {
    fn default() -> Self {
        Self {
            min_water: DEFAULT_MIN_WATER,
            max_water: DEFAULT_MAX_WATER,
            water_floor: DEFAULT_MIN_WATER,
            high_water: DEFAULT_MIN_WATER,
            requested_us: u64::MAX,
            device_open: false,
            in_device_open: false,
        }
    }
}

impl LatencyControl {
    fn max_rewind_bytes(self) -> usize {
        if self.device_open {
            self.high_water.saturating_sub(self.water_floor) * FRAME_BYTES
        } else {
            0
        }
    }
}

#[derive(Default)]
struct LiveLatency {
    hw_latency_us: u64,
    observer: Option<ring::Observer>,
}

impl LiveLatency {
    fn total_micros(&self) -> u64 {
        let queued_us = self
            .observer
            .as_ref()
            .map_or(0, |observer| frames_to_usec(observer.queued(), RATE));
        self.hw_latency_us.saturating_add(queued_us)
    }
}

struct SinkIo {
    // Field drop order: `mq` -> `sink` -> `poll` after `Sink::drop` unlinks the sink and joins the
    // I/O thread.
    mq: ThreadMq,
    sink: PaSinkHandle,
    poll: RtPoll,
    wake: Arc<WakeEvent>,
    start_generation: Arc<AtomicU64>,
    live_latency: RefCell<LiveLatency>,
    latency_control: Cell<LatencyControl>,
    drain_on_shutdown: AtomicBool,
    focus: Arc<FocusState>,
    activity: Cell<Option<ActivitySender>>,
}

pub(super) struct Sink {
    hooks: Option<SinkInputHooks>,
    thread: NonNull<pa_thread>,
    io: Pinned<SinkIo>,
}

impl Sink {
    /// # Safety
    /// The caller owns the Core's mainloop lock and the Core outlives the sink.
    pub(super) unsafe fn new(
        core: NonNull<pa_core>,
        activity: ActivitySender,
        focus: Arc<FocusState>,
        wake: Arc<WakeEvent>,
    ) -> Result<Self, i32> {
        let start_generation = Arc::new(AtomicU64::new(0));
        let poll = RtPoll::new()?;
        // SAFETY: Caller holds `core`'s mainloop lock; `poll` outlives `mq` both on error and inside
        // `SinkIo`.
        let mq = unsafe { ThreadMq::new(core, &poll)? };
        // SAFETY: Caller holds `core`'s mainloop lock and `core` outlives the sink.
        let sink = unsafe { PaSinkHandle::create(core, RATE)? };
        // SAFETY: Caller holds `core`'s mainloop lock; `hooks` drops before `core` on error and in
        // `Sink::drop` before `pa_sink_unlink`.
        let hooks = unsafe {
            SinkInputHooks::connect(core, Arc::clone(&start_generation), Arc::clone(&wake))?
        };
        let io = Pinned::new(SinkIo {
            mq,
            sink,
            poll,
            wake,
            start_generation,
            live_latency: RefCell::new(LiveLatency::default()),
            latency_control: Cell::new(LatencyControl::default()),
            drain_on_shutdown: AtomicBool::new(false),
            focus,
            activity: Cell::new(Some(activity)),
        });
        let userdata = io.as_ptr().cast::<c_void>();
        // SAFETY: `io` has a stable heap address for the lifetime of `Sink`; `pa_sink_put` is only
        // invoked after the I/O thread has started.
        let thread = unsafe {
            let raw_sink = io.sink.as_ptr();
            (*raw_sink).userdata = userdata;
            (*raw_sink).parent.process_msg = Some(SinkIo::process_message);
            (*raw_sink).update_requested_latency = Some(SinkIo::update_requested_latency);
            pa_sink_set_asyncmsgq(raw_sink, io.mq.inq());
            pa_sink_set_rtpoll(raw_sink, io.poll.as_ptr());
            pa_sink_set_max_rewind(raw_sink, 0);
            pa_sink_set_latency_range(raw_sink, INITIAL_MIN_LATENCY_US, INITIAL_MAX_LATENCY_US);
            pa_sink_set_max_request(raw_sink, DEFAULT_MIN_WATER * FRAME_BYTES);
            let thread = NonNull::new(pa_thread_new(
                c"asl-sink".as_ptr(),
                Some(SinkIo::thread_main),
                userdata,
            ))
            .ok_or(libc::EAGAIN)?;
            pa_sink_put(raw_sink);
            thread
        };
        Ok(Self {
            hooks: Some(hooks),
            thread,
            io,
        })
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // Disconnect core hooks before unlinking the sink so teardown emits no further wakeups.
        self.hooks.take();
        // SAFETY: The owner holds the mainloop lock. Unlink detaches clients, shutdown wakes the
        // I/O poll immediately, and `pa_thread_free` joins before `self.io` drops `mq` -> `sink` ->
        // `poll`.
        unsafe {
            let raw_sink = self.io.sink.as_ptr();
            self.io.drain_on_shutdown.store(
                (*raw_sink).state != pa_sink_state_PA_SINK_SUSPENDED,
                Ordering::Release,
            );
            pa_sink_unlink(raw_sink);
            pa_asyncmsgq_send(
                self.io.mq.inq(),
                ptr::null_mut(),
                PA_MESSAGE_SHUTDOWN,
                ptr::null(),
                0,
                ptr::null(),
            );
            pa_thread_free(self.thread.as_ptr());
        }
    }
}

pub(super) fn raise_audio_priority() {
    // SAFETY: `setpriority(PRIO_PROCESS, 0, nice)` adjusts only the calling Linux thread's nice
    // value (`THREAD_PRIORITY_AUDIO` = -16); failures are tolerated.
    unsafe {
        if libc::setpriority(libc::PRIO_PROCESS, 0, -16) != 0 {
            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, -10);
        }
    }
}

impl SinkIo {
    unsafe extern "C" fn update_requested_latency(sink: *mut pa_sink) {
        let Some(sink) = NonNull::new(sink) else {
            return;
        };
        let raw_sink = sink.as_ptr();
        // SAFETY: PA invokes `update_requested_latency` on the sink I/O thread with a linked sink
        // whose `userdata` points to our pinned `SinkIo`.
        unsafe {
            let Some(io) = NonNull::new((*raw_sink).userdata.cast::<Self>()) else {
                return;
            };
            let io = io.as_ref();
            let mut ctrl = io.latency_control.get();
            let requested_us = pa_sink_get_requested_latency_within_thread(raw_sink);
            let old_high_water = ctrl.high_water;
            let new_high_water = target_high_water(
                requested_us,
                RATE,
                ctrl.min_water,
                ctrl.max_water,
                ctrl.water_floor,
            );
            ctrl.requested_us = requested_us;
            ctrl.high_water = new_high_water;
            io.latency_control.set(ctrl);

            // Request rewind before lowering `max_rewind` because PA caps the request against the
            // previous `max_rewind` (matching upstream `alsa-sink.c:update_sw_params`).
            if ctrl.device_open && !ctrl.in_device_open && new_high_water < old_high_water {
                pa_sink_request_rewind(raw_sink, usize::MAX);
            }
            pa_sink_set_max_rewind_within_thread(raw_sink, ctrl.max_rewind_bytes());
            pa_sink_set_max_request_within_thread(raw_sink, new_high_water * FRAME_BYTES);
        }
    }

    unsafe extern "C" fn process_message(
        object: *mut pa_msgobject,
        code: i32,
        data: *mut c_void,
        offset: i64,
        chunk: *mut pa_memchunk,
    ) -> i32 {
        let Some(sink) = NonNull::new(object.cast::<pa_sink>()) else {
            return -1;
        };
        let sink = sink.as_ptr();
        // SAFETY: This handler is installed only on our live sink. PA owns the latency
        // destination for GET_LATENCY. OUTPUT_FAILED is dispatched on the control mainloop.
        unsafe {
            if code == pa_sink_message_PA_SINK_MESSAGE_GET_LATENCY as i32 {
                let Some(io) = NonNull::new((*sink).userdata.cast::<Self>()) else {
                    return -1;
                };
                data.cast::<i64>()
                    .write(io.as_ref().live_latency.borrow().total_micros() as i64);
                return 0;
            }
            if code == OUTPUT_FAILED {
                if (*sink).state != pa_sink_state_PA_SINK_UNLINKED {
                    return pa_sink_suspend(sink, true, pa_suspend_cause_PA_SUSPEND_UNAVAILABLE);
                }
                return 0;
            }
            pa_sink_process_msg(object, code, data, offset, chunk)
        }
    }

    unsafe extern "C" fn thread_main(userdata: *mut c_void) {
        let Some(io_ptr) = NonNull::new(userdata.cast::<Self>()) else {
            return;
        };
        raise_audio_priority();
        // SAFETY: The owner pins `SinkIo` until it joins this PA thread.
        let io = unsafe { io_ptr.as_ref() };
        // SAFETY: install stores this queue in thread-local state until the PA thread exits.
        unsafe { pa_thread_mq_install(io.mq.as_ptr()) };
        let mut activity = io.activity.take();
        let mut playback = Playback::new(RATE, Arc::clone(&io.wake));
        let mut demand = PlaybackActivity::IDLE;
        let result = io.run(&mut playback, &mut demand, activity.as_mut());
        if result.is_ok()
            && io.drain_on_shutdown.load(Ordering::Acquire)
            && io.focus.mode() != FocusMode::Suspend
            && let Some(remaining) = playback.stop_or_drain(false)
        {
            std::thread::sleep(remaining.min(MAX_TAIL));
        }
        drop(playback);
        io.on_device_closed();
        if let Some(mut activity) = activity {
            if demand.active {
                activity.set(PlaybackActivity {
                    active: false,
                    generation: demand.generation,
                });
            }
            activity.close();
        }
        if let Err(error) = result {
            let _ = writeln!(std::io::stderr().lock(), "asl audio output: {error}");
            // SAFETY: outq dispatches on the mainloop. Continue servicing control messages
            // until shutdown, including the synchronous state change from pa_sink_suspend.
            unsafe {
                pa_asyncmsgq_post(
                    io.mq.outq(),
                    io.sink.as_ptr().cast(),
                    OUTPUT_FAILED,
                    ptr::null(),
                    0,
                    ptr::null(),
                    None,
                );
                pa_asyncmsgq_wait_for(io.mq.inq(), PA_MESSAGE_SHUTDOWN);
            }
        }
    }

    fn run(
        &self,
        playback: &mut Playback,
        demand: &mut PlaybackActivity,
        mut activity: Option<&mut ActivitySender>,
    ) -> Result<(), String> {
        // SAFETY: `self.poll` outlives `_wake_item`, which frees the item before `run` returns.
        let _wake_item = unsafe { WakePollItem::attach(&self.poll, Arc::clone(&self.wake))? };
        let mut duck = DuckRamp::default();
        let mut last_focus = FocusMode::Suspend;
        loop {
            self.wake.clear_signal();
            let interval = self.step(
                playback,
                &mut duck,
                &mut last_focus,
                demand,
                activity.as_deref_mut(),
            );
            // SAFETY: The queue, wake item, and timer belong to the same live poll.
            let result = unsafe {
                if let Some(delay) = interval {
                    let micros = u64::try_from(delay.as_micros()).unwrap_or(u64::MAX).max(1);
                    pa_rtpoll_set_timer_relative(self.poll.as_ptr(), micros);
                } else {
                    pa_rtpoll_set_timer_disabled(self.poll.as_ptr());
                }
                pa_rtpoll_run(self.poll.as_ptr())
            };
            if result == 0 {
                return Ok(());
            }
            if result < 0 {
                return Err(format!("pa_rtpoll_run returned {result}"));
            }
        }
    }

    fn step(
        &self,
        playback: &mut Playback,
        duck: &mut DuckRamp,
        last_focus: &mut FocusMode,
        demand: &mut PlaybackActivity,
        activity: Option<&mut ActivitySender>,
    ) -> Option<Duration> {
        let raw_sink = self.sink.as_ptr();
        // SAFETY: Only this PA I/O thread reads `thread_info`.
        let state = unsafe { (*raw_sink).thread_info.state };
        let active = state == pa_sink_state_PA_SINK_RUNNING;
        let focus = self.focus.mode();
        let paused = focus == FocusMode::Suspend
            || state == pa_sink_state_PA_SINK_SUSPENDED
            || (state == pa_sink_state_PA_SINK_UNLINKED
                && !self.drain_on_shutdown.load(Ordering::Acquire));

        let prev_focus = *last_focus;
        *last_focus = focus;
        let rewound = self.service_rewind(
            state,
            !paused && active && playback.can_rewind(),
            prev_focus,
            focus,
            playback,
            duck,
        );

        let interval = if paused || !active {
            let wait = playback.stop_or_drain(paused);
            if wait.is_none() {
                self.on_device_closed();
                duck.reset(focus == FocusMode::Duck);
            }
            wait
        } else {
            Some(self.pump_active(playback, duck, focus == FocusMode::Duck, rewound))
        };

        let needed = active || (!paused && interval.is_some());
        let next = PlaybackActivity {
            active: needed,
            generation: if needed {
                self.start_generation.load(Ordering::Acquire)
            } else {
                demand.generation
            },
        };
        if *demand != next {
            *demand = next;
            if let Some(activity) = activity {
                activity.set(next);
            }
        }
        interval
    }

    fn service_rewind(
        &self,
        state: pa_sink_state_t,
        can_rewind: bool,
        prev_focus: FocusMode,
        focus: FocusMode,
        playback: &mut Playback,
        duck: &mut DuckRamp,
    ) -> bool {
        let is_linked = state == pa_sink_state_PA_SINK_RUNNING
            || state == pa_sink_state_PA_SINK_IDLE
            || state == pa_sink_state_PA_SINK_SUSPENDED;
        if !is_linked {
            return false;
        }
        let raw_sink = self.sink.as_ptr();
        // SAFETY: Only this PA I/O thread requests and processes rewinds on a linked sink.
        unsafe {
            if can_rewind
                && focus != prev_focus
                && (focus == FocusMode::Duck || prev_focus == FocusMode::Duck)
                && (*raw_sink).thread_info.max_rewind > 0
            {
                pa_sink_request_rewind(raw_sink, usize::MAX);
            }
            if !(*raw_sink).thread_info.rewind_requested {
                return false;
            }
            if !can_rewind {
                pa_sink_process_rewind(raw_sink, 0);
                return false;
            }
            let req_frames = (*raw_sink).thread_info.rewind_nbytes / FRAME_BYTES;
            let actual = playback.rewind(req_frames);
            duck.rewind(actual);
            pa_sink_process_rewind(raw_sink, actual * FRAME_BYTES);
            actual > 0
        }
    }

    fn pump_active(
        &self,
        playback: &mut Playback,
        duck: &mut DuckRamp,
        ducked: bool,
        force_refill: bool,
    ) -> Duration {
        match playback.ensure_open() {
            OpenState::Backoff(wait) => {
                self.on_device_closed();
                return wait;
            }
            OpenState::Opened(opened) => {
                duck.reset(ducked);
                self.on_device_opened(opened);
            }
            OpenState::Ready => {
                duck.set_ducked(ducked);
            }
        }
        let requested_us = self.latency_control.get().requested_us;
        match playback.pump_device(requested_us, force_refill, |samples| {
            self.render(samples);
            duck.apply(samples);
        }) {
            PumpResult::Active {
                wait,
                high_water,
                water_floor,
                hw_latency_us,
            } => {
                self.sync_active_latency(high_water, water_floor, hw_latency_us);
                wait
            }
            PumpResult::Retry(wait) => {
                self.on_device_closed();
                wait
            }
        }
    }

    fn on_device_opened(&self, opened: OpenedDevice) {
        let mut ctrl = self.latency_control.get();
        ctrl.min_water = opened.geometry.min_water;
        ctrl.max_water = opened.geometry.max_water;
        ctrl.water_floor = opened.water_floor;
        ctrl.device_open = true;
        ctrl.in_device_open = true;
        self.latency_control.set(ctrl);

        let (min_us, max_us) = opened.geometry.latency_range_usec();
        let raw_sink = self.sink.as_ptr();
        // SAFETY: Runs exclusively on the PA sink I/O thread; `latency_range_usec()` enforces
        // PulseAudio's `[ABSOLUTE_MIN_LATENCY, ABSOLUTE_MAX_LATENCY]` bounds, and `in_device_open`
        // prevents a re-entrant `update_requested_latency` from requesting a rewind before the
        // initial render.
        let requested_us = unsafe {
            pa_sink_set_latency_range_within_thread(raw_sink, min_us, max_us);
            pa_sink_get_requested_latency_within_thread(raw_sink)
        };
        ctrl = self.latency_control.get();
        ctrl.in_device_open = false;
        ctrl.requested_us = requested_us;
        let high_water = target_high_water(
            requested_us,
            RATE,
            ctrl.min_water,
            ctrl.max_water,
            ctrl.water_floor,
        );
        ctrl.high_water = high_water;
        self.latency_control.set(ctrl);
        self.apply_sink_limits(ctrl);
        *self.live_latency.borrow_mut() = LiveLatency {
            hw_latency_us: opened.hw_latency_us,
            observer: Some(opened.observer),
        };
    }

    fn sync_active_latency(&self, high_water: usize, water_floor: usize, hw_latency_us: u64) {
        let mut ctrl = self.latency_control.get();
        ctrl.high_water = high_water;
        ctrl.water_floor = water_floor;
        self.latency_control.set(ctrl);
        self.apply_sink_limits(ctrl);
        self.live_latency.borrow_mut().hw_latency_us = hw_latency_us;
    }

    fn on_device_closed(&self) {
        let prev = self.latency_control.get();
        let ctrl = LatencyControl {
            water_floor: prev.min_water,
            high_water: prev.min_water,
            device_open: false,
            in_device_open: false,
            ..prev
        };
        self.latency_control.set(ctrl);
        self.apply_sink_limits(ctrl);
        *self.live_latency.borrow_mut() = LiveLatency::default();
    }

    fn apply_sink_limits(&self, ctrl: LatencyControl) {
        let raw_sink = self.sink.as_ptr();
        // SAFETY: Runs exclusively on the PA sink I/O thread; PA early-returns if unchanged and
        // guards input/monitor updates on `PA_SINK_IS_LINKED`.
        unsafe {
            pa_sink_set_max_rewind_within_thread(raw_sink, ctrl.max_rewind_bytes());
            pa_sink_set_max_request_within_thread(raw_sink, ctrl.high_water * FRAME_BYTES);
        }
    }

    fn render(&self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }
        let raw_sink = self.sink.as_ptr();
        // SAFETY: Playback requests complete interleaved stereo frames. The fixed block
        // borrows this slice only until unref_fixed, which detaches any monitor references.
        unsafe {
            let length = size_of_val(samples);
            let pool = (*(*raw_sink).core).mempool;
            let Some(block) = NonNull::new(pa_memblock_new_fixed(
                pool,
                samples.as_mut_ptr().cast(),
                length,
                false,
            )) else {
                samples.fill(0.0);
                return;
            };
            let mut target = pa_memchunk {
                memblock: block.as_ptr(),
                index: 0,
                length,
            };
            pa_sink_render_into_full(raw_sink, &mut target);
            pa_memblock_unref_fixed(block.as_ptr());
        }
    }
}
