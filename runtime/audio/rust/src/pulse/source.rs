use super::{
    ffi::*,
    sink::raise_audio_priority,
    sink_handles::{Pinned, RtPoll, ThreadMq, WakePollItem},
    source_handles::{PaSourceHandle, SourceOutputHooks},
};
use crate::{
    AudioCallbacks,
    activity::{CaptureAuth, CaptureAuthMode, CaptureDemand, CaptureDemandSender},
    capture_ring,
    input::{Capture, CaptureOpenState, CapturePumpResult, OpenedInput},
    policy::frames_to_usec,
    wake::WakeEvent,
};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    io::Write,
    ptr::{self, NonNull},
    sync::Arc,
    time::Duration,
};

const RATE: u32 = 48_000;
const FRAME_BYTES: usize = size_of::<f32>();
const INITIAL_MIN_LATENCY_US: u64 = 8_000;
const INITIAL_MAX_LATENCY_US: u64 = 64_000;
const MAX_POST_FRAMES: usize = 4096;
const UNALIGNED_FALLBACK_FRAMES: usize = 256;
const INPUT_FAILED: i32 = pa_source_message_PA_SOURCE_MESSAGE_MAX as i32;
const KILL_OUTPUTS: i32 = INPUT_FAILED + 1;

#[derive(Default)]
struct LiveCaptureLatency {
    hw_latency_us: u64,
    observer: Option<capture_ring::Observer>,
}

impl LiveCaptureLatency {
    fn total_micros(&self) -> u64 {
        let queued_us = self
            .observer
            .as_ref()
            .map_or(0, |observer| frames_to_usec(observer.available(), RATE));
        self.hw_latency_us.saturating_add(queued_us)
    }
}

/// Reuses a single ~64 KiB PulseAudio mempool block across `pa_source_post` bursts by advancing
/// `chunk.index`, allocating a new block only when the remaining tail cannot fit `nbytes`.
struct PostBuffer {
    block: Option<NonNull<pa_memblock>>,
    index: usize,
    capacity: usize,
}

impl PostBuffer {
    const fn new() -> Self {
        Self {
            block: None,
            index: 0,
            capacity: 0,
        }
    }

    fn reset(&mut self) {
        if let Some(block) = self.block.take() {
            // SAFETY: `block` came from `pa_memblock_new` and its remaining reference is owned
            // exclusively by `PostBuffer`.
            unsafe {
                pa_memblock_unref(block.as_ptr());
            }
        }
        self.index = 0;
        self.capacity = 0;
    }

    fn ensure_space(
        &mut self,
        pool: *mut pa_mempool,
        nbytes: usize,
    ) -> Option<NonNull<pa_memblock>> {
        let remaining = self.capacity.saturating_sub(self.index);
        if let Some(block) = self.block
            && remaining >= nbytes
        {
            return Some(block);
        }
        self.reset();
        // SAFETY: `pool` belongs to the live `pa_core`. Passing `usize::MAX` (`(size_t)-1`)
        // requests one maximum-size mempool slot (~64 KiB) for zero-copy sub-slicing.
        let block = unsafe { NonNull::new(pa_memblock_new(pool, usize::MAX)) }?;
        // SAFETY: `block` is live and non-null.
        let raw_len = unsafe { pa_memblock_get_length(block.as_ptr()) };
        let aligned_len = raw_len - (raw_len % FRAME_BYTES);
        if aligned_len < FRAME_BYTES {
            // SAFETY: Release unusable block before returning.
            unsafe {
                pa_memblock_unref(block.as_ptr());
            }
            return None;
        }
        self.block = Some(block);
        self.index = 0;
        self.capacity = aligned_len;
        Some(block)
    }
}

impl Drop for PostBuffer {
    fn drop(&mut self) {
        self.reset();
    }
}

struct SourceIo {
    // Field drop order: `mq` -> `source` -> `poll` after `Source::drop` unlinks the source and
    // joins the I/O thread.
    mq: ThreadMq,
    source: PaSourceHandle,
    poll: RtPoll,
    wake: Arc<WakeEvent>,
    auth: Arc<CaptureAuth>,
    capture_demand: Cell<Option<CaptureDemandSender>>,
    live_latency: RefCell<LiveCaptureLatency>,
    requested_us: Cell<u64>,
}

pub(super) struct Source {
    hooks: Option<SourceOutputHooks>,
    thread: NonNull<pa_thread>,
    io: Pinned<SourceIo>,
}

impl Source {
    /// # Safety
    /// Caller holds `core`'s mainloop lock and `core` outlives `Source`.
    pub(super) unsafe fn new(
        core: NonNull<pa_core>,
        capture_demand: CaptureDemandSender,
        auth: Arc<CaptureAuth>,
        wake: Arc<WakeEvent>,
        callbacks: Arc<dyn AudioCallbacks>,
    ) -> Result<Self, i32> {
        let poll = RtPoll::new()?;
        // SAFETY: Caller holds `core`'s mainloop lock; `poll` outlives `mq` both on error and
        // inside `SourceIo`.
        let mq = unsafe { ThreadMq::new(core, &poll)? };
        // SAFETY: Caller holds `core`'s mainloop lock and `core` outlives the source.
        let source = unsafe { PaSourceHandle::create(core, RATE)? };
        // SAFETY: Caller holds `core`'s mainloop lock; `hooks` drops before `source` unlinks and
        // before `core` drops.
        let hooks = unsafe {
            SourceOutputHooks::connect(core, source.as_ptr(), Arc::clone(&wake), callbacks)?
        };
        let io = Pinned::new(SourceIo {
            mq,
            source,
            poll,
            wake,
            auth,
            capture_demand: Cell::new(Some(capture_demand)),
            live_latency: RefCell::new(LiveCaptureLatency::default()),
            requested_us: Cell::new(u64::MAX),
        });
        let userdata = io.as_ptr().cast::<c_void>();
        // SAFETY: `io` has a stable heap address for the lifetime of `Source`; `pa_source_put` and
        // `pa_core_set_configured_default_source` run only after the I/O thread has started.
        let thread = unsafe {
            let raw_source = io.source.as_ptr();
            (*raw_source).userdata = userdata;
            (*raw_source).parent.process_msg = Some(SourceIo::process_message);
            (*raw_source).update_requested_latency = Some(SourceIo::update_requested_latency);
            pa_source_set_asyncmsgq(raw_source, io.mq.inq());
            pa_source_set_rtpoll(raw_source, io.poll.as_ptr());
            pa_source_set_latency_range(raw_source, INITIAL_MIN_LATENCY_US, INITIAL_MAX_LATENCY_US);
            let thread = NonNull::new(pa_thread_new(
                c"asl-source".as_ptr(),
                Some(SourceIo::thread_main),
                userdata,
            ))
            .ok_or(libc::EAGAIN)?;
            pa_source_put(raw_source);
            pa_core_set_configured_default_source(core.as_ptr(), c"asl_input".as_ptr());
            thread
        };
        Ok(Self {
            hooks: Some(hooks),
            thread,
            io,
        })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // Disconnect core hooks before unlinking so teardown emits no further callbacks or wakeups.
        self.hooks.take();
        // SAFETY: Caller holds the mainloop lock. Unlink detaches all capture clients, shutdown
        // wakes the I/O poll immediately, and `pa_thread_free` joins before `self.io` drops
        // `mq` -> `source` -> `poll`.
        unsafe {
            pa_source_unlink(self.io.source.as_ptr());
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

impl SourceIo {
    unsafe extern "C" fn update_requested_latency(source: *mut pa_source) {
        let Some(source) = NonNull::new(source) else {
            return;
        };
        let raw_source = source.as_ptr();
        // SAFETY: PA invokes `update_requested_latency` on `asl-source` I/O thread with our
        // pinned `SourceIo` stored in `userdata`.
        unsafe {
            let Some(io) = NonNull::new((*raw_source).userdata.cast::<Self>()) else {
                return;
            };
            let requested_us = pa_source_get_requested_latency_within_thread(raw_source);
            io.as_ref().requested_us.set(requested_us);
        }
    }

    unsafe extern "C" fn process_message(
        object: *mut pa_msgobject,
        code: i32,
        data: *mut c_void,
        offset: i64,
        chunk: *mut pa_memchunk,
    ) -> i32 {
        let Some(source) = NonNull::new(object.cast::<pa_source>()) else {
            return -1;
        };
        let source = source.as_ptr();
        // SAFETY: Installed only on our live source. `GET_LATENCY` runs on `asl-source`;
        // `INPUT_FAILED` and `KILL_OUTPUTS` are dispatched on `asl-pa` mainloop context.
        unsafe {
            if code == pa_source_message_PA_SOURCE_MESSAGE_GET_LATENCY as i32 {
                let Some(io) = NonNull::new((*source).userdata.cast::<Self>()) else {
                    return -1;
                };
                data.cast::<i64>()
                    .write(io.as_ref().live_latency.borrow().total_micros() as i64);
                return 0;
            }
            if code == INPUT_FAILED {
                if (*source).state != pa_source_state_PA_SOURCE_UNLINKED {
                    return pa_source_suspend(
                        source,
                        true,
                        pa_suspend_cause_PA_SUSPEND_UNAVAILABLE,
                    );
                }
                return 0;
            }
            if code == KILL_OUTPUTS {
                let Some(io) = NonNull::new((*source).userdata.cast::<Self>()) else {
                    return 0;
                };
                if (*source).state != pa_source_state_PA_SOURCE_UNLINKED
                    && io.as_ref().auth.mode() == CaptureAuthMode::Denied
                {
                    Self::kill_all_outputs(source);
                }
                return 0;
            }
            pa_source_process_msg(object, code, data, offset, chunk)
        }
    }

    /// # Safety
    /// Must run on the PulseAudio mainloop thread (`pa_assert_ctl_context`) with a linked `source`.
    unsafe fn kill_all_outputs(source: *mut pa_source) {
        let mut prev: *mut pa_source_output = ptr::null_mut();
        // SAFETY: Caller guarantees mainloop context and a linked `source` whose `outputs` idxset
        // is valid; `pa_source_output_kill` unlinks and removes each entry from `outputs`.
        unsafe {
            loop {
                let output =
                    pa_idxset_first((*source).outputs, ptr::null_mut()).cast::<pa_source_output>();
                if output.is_null() || output == prev {
                    break;
                }
                prev = output;
                pa_source_output_kill(output);
            }
            let _ = pa_source_update_status(source);
        }
    }

    unsafe extern "C" fn thread_main(userdata: *mut c_void) {
        let Some(io_ptr) = NonNull::new(userdata.cast::<Self>()) else {
            return;
        };
        raise_audio_priority();
        // SAFETY: `Source` keeps `SourceIo` pinned until `pa_thread_free` joins this thread.
        let io = unsafe { io_ptr.as_ref() };
        // SAFETY: Stores this thread's message queue in PA TLS until thread exit.
        unsafe { pa_thread_mq_install(io.mq.as_ptr()) };
        let mut capture_demand = io.capture_demand.take();
        let mut capture = Capture::new(RATE, Arc::clone(&io.wake));
        let mut post_buf = PostBuffer::new();
        let mut demand = CaptureDemand::IDLE;
        let result = io.run(
            &mut capture,
            &mut post_buf,
            &mut demand,
            capture_demand.as_mut(),
        );
        capture.stop();
        post_buf.reset();
        io.on_device_closed();
        if let Some(mut capture_demand) = capture_demand {
            if demand.active {
                capture_demand.set(CaptureDemand {
                    active: false,
                    generation: demand.generation,
                });
            }
            capture_demand.close();
        }
        if let Err(error) = result {
            let _ = writeln!(std::io::stderr().lock(), "asl audio input: {error}");
            // SAFETY: `outq` dispatches on the mainloop; continue servicing messages until
            // shutdown so `pa_source_suspend` completes without deadlocking.
            unsafe {
                pa_asyncmsgq_post(
                    io.mq.outq(),
                    io.source.as_ptr().cast(),
                    INPUT_FAILED,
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
        capture: &mut Capture,
        post_buf: &mut PostBuffer,
        demand: &mut CaptureDemand,
        mut capture_demand: Option<&mut CaptureDemandSender>,
    ) -> Result<(), String> {
        // SAFETY: `self.poll` outlives `_wake_item`, which drops before `run` returns.
        let _wake_item = unsafe { WakePollItem::attach(&self.poll, Arc::clone(&self.wake))? };
        let mut kill_posted = false;
        loop {
            self.wake.clear_signal();
            let interval = self.step(
                capture,
                post_buf,
                demand,
                capture_demand.as_deref_mut(),
                &mut kill_posted,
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
        capture: &mut Capture,
        post_buf: &mut PostBuffer,
        demand: &mut CaptureDemand,
        capture_demand: Option<&mut CaptureDemandSender>,
        kill_posted: &mut bool,
    ) -> Option<Duration> {
        let raw_source = self.source.as_ptr();
        // SAFETY: Only this PA I/O thread reads `thread_info`.
        let state = unsafe { (*raw_source).thread_info.state };
        let active = state == pa_source_state_PA_SOURCE_RUNNING;

        if !active {
            self.close_device(capture, post_buf);
            *kill_posted = false;
            self.auth.reset_for_idle();
            if demand.active {
                demand.active = false;
                if let Some(capture_demand) = capture_demand {
                    capture_demand.set(*demand);
                }
            }
            return None;
        }

        if !demand.active {
            demand.active = true;
            demand.generation = demand.generation.wrapping_add(1);
            if let Some(capture_demand) = capture_demand {
                capture_demand.set(*demand);
            }
        }

        let auth_mode = self.auth.mode();
        if auth_mode == CaptureAuthMode::Authorized {
            *kill_posted = false;
            return Some(self.pump_active(capture, post_buf));
        }
        self.close_device(capture, post_buf);
        if auth_mode == CaptureAuthMode::Denied && !*kill_posted {
            *kill_posted = true;
            // SAFETY: Posts `KILL_OUTPUTS` to the PA mainloop (`outq`) for our live source.
            unsafe {
                pa_asyncmsgq_post(
                    self.mq.outq(),
                    raw_source.cast(),
                    KILL_OUTPUTS,
                    ptr::null(),
                    0,
                    ptr::null(),
                    None,
                );
            }
        }
        None
    }

    fn close_device(&self, capture: &mut Capture, post_buf: &mut PostBuffer) {
        capture.stop();
        post_buf.reset();
        self.on_device_closed();
    }

    fn pump_active(&self, capture: &mut Capture, post_buf: &mut PostBuffer) -> Duration {
        match capture.ensure_open() {
            CaptureOpenState::Backoff(wait) => {
                post_buf.reset();
                self.on_device_closed();
                return wait;
            }
            CaptureOpenState::Opened(opened) => self.on_device_opened(opened),
            CaptureOpenState::Ready => {}
        }
        let requested_us = self.requested_us.get();
        match capture.pump_device(requested_us, |consumer| {
            self.post_available(consumer, post_buf);
        }) {
            CapturePumpResult::Active {
                wait,
                hw_latency_us,
            } => {
                self.live_latency.borrow_mut().hw_latency_us = hw_latency_us;
                wait
            }
            CapturePumpResult::Retry(wait) => {
                post_buf.reset();
                self.on_device_closed();
                wait
            }
        }
    }

    fn on_device_opened(&self, opened: OpenedInput) {
        let (min_us, max_us) = opened.geometry.latency_range_usec();
        let raw_source = self.source.as_ptr();
        // SAFETY: Runs exclusively on `asl-source` I/O thread; `latency_range_usec()` enforces
        // PulseAudio's `[ABSOLUTE_MIN_LATENCY, ABSOLUTE_MAX_LATENCY]` bounds.
        let requested_us = unsafe {
            pa_source_set_latency_range_within_thread(raw_source, min_us, max_us);
            pa_source_get_requested_latency_within_thread(raw_source)
        };
        self.requested_us.set(requested_us);
        *self.live_latency.borrow_mut() = LiveCaptureLatency {
            hw_latency_us: opened.hw_latency_us,
            observer: Some(opened.observer),
        };
    }

    fn on_device_closed(&self) {
        *self.live_latency.borrow_mut() = LiveCaptureLatency::default();
    }

    fn post_available(&self, consumer: &mut capture_ring::Consumer, post_buf: &mut PostBuffer) {
        let raw_source = self.source.as_ptr();
        // SAFETY: `raw_source` and its `core->mempool` remain live for the lifetime of `SourceIo`.
        let pool = unsafe { (*(*raw_source).core).mempool };
        while consumer.available() > 0 {
            let want_frames = consumer.available().min(MAX_POST_FRAMES);
            let want_bytes = want_frames * FRAME_BYTES;
            let Some(block) = post_buf.ensure_space(pool, want_bytes) else {
                let _ = consumer.skip_excess(0);
                return;
            };
            let fit_frames = want_frames.min((post_buf.capacity - post_buf.index) / FRAME_BYTES);
            if fit_frames == 0 {
                post_buf.reset();
                return;
            }
            let offset = post_buf.index;
            let read_frames = Self::fill_memblock_slice(block, offset, fit_frames, consumer);
            if read_frames == 0 {
                break;
            }
            let posted_bytes = read_frames * FRAME_BYTES;
            let chunk = pa_memchunk {
                memblock: block.as_ptr(),
                index: offset,
                length: posted_bytes,
            };
            // SAFETY: Runs on `asl-source` I/O thread while `raw_source` is linked and running;
            // `chunk` references a frame-aligned sub-slice of `block` after `pa_memblock_release`.
            unsafe {
                pa_source_post(raw_source, &raw const chunk);
            }
            post_buf.index += posted_bytes;
            if post_buf.index >= post_buf.capacity {
                post_buf.reset();
            }
        }
    }

    fn fill_memblock_slice(
        block: NonNull<pa_memblock>,
        offset: usize,
        fit_frames: usize,
        consumer: &mut capture_ring::Consumer,
    ) -> usize {
        // SAFETY: `block` is live; `pa_memblock_acquire` returns a writable pointer valid until
        // `pa_memblock_release` below. The sub-range `[offset..offset + fit_frames * FRAME_BYTES]`
        // has not been posted to any client yet.
        let base = unsafe { pa_memblock_acquire(block.as_ptr()) };
        let read = if base.is_null() {
            0
        } else {
            // SAFETY: `offset + fit_frames * FRAME_BYTES <= block_capacity`.
            let dst_bytes = unsafe { base.cast::<u8>().add(offset) };
            if (dst_bytes as usize).is_multiple_of(align_of::<f32>()) {
                // SAFETY: `dst_bytes` is properly aligned for `f32` and exclusively writable here.
                let dst =
                    unsafe { std::slice::from_raw_parts_mut(dst_bytes.cast::<f32>(), fit_frames) };
                consumer.read_into(dst)
            } else {
                let mut scratch = [0.0f32; UNALIGNED_FALLBACK_FRAMES];
                let to_read = fit_frames.min(scratch.len());
                let count = consumer.read_into(&mut scratch[..to_read]);
                // SAFETY: Copies `count * FRAME_BYTES` initialized bytes into `[offset..]`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        scratch.as_ptr().cast::<u8>(),
                        dst_bytes,
                        count * FRAME_BYTES,
                    );
                }
                count
            }
        };
        // SAFETY: Pairs with `pa_memblock_acquire` above.
        unsafe {
            pa_memblock_release(block.as_ptr());
        }
        read
    }
}
