use super::ffi::*;
use crate::{
    FocusMode,
    activity::ActivitySender,
    output::{MAX_TAIL, Playback},
};
use std::{
    cell::Cell,
    ffi::c_void,
    io::Write,
    mem::{MaybeUninit, size_of_val},
    ops::Deref,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

const RATE: u32 = 48_000;
const FRAME_BYTES: usize = 2 * size_of::<f32>();
const MAX_REQUEST_FRAMES: usize = 1024;
const OUTPUT_FAILED: i32 = pa_sink_message_PA_SINK_MESSAGE_MAX as i32;

const SET_FOCUS: i32 = OUTPUT_FAILED + 1;

struct RtPoll(NonNull<pa_rtpoll>);

impl RtPoll {
    fn new() -> Result<Self, i32> {
        // SAFETY: `pa_rtpoll_new` allocates a new rtpoll or returns null on OOM.
        let ptr = unsafe { NonNull::new(pa_rtpoll_new()) }.ok_or(libc::ENOMEM)?;
        Ok(Self(ptr))
    }

    fn as_ptr(&self) -> *mut pa_rtpoll {
        self.0.as_ptr()
    }
}

impl Drop for RtPoll {
    fn drop(&mut self) {
        // SAFETY: `ThreadMq` and `PaSinkHandle` are dropped before `RtPoll`, and the sink I/O
        // thread has already joined.
        unsafe {
            pa_rtpoll_free(self.0.as_ptr());
        }
    }
}

struct ThreadMq(NonNull<pa_thread_mq>);

impl ThreadMq {
    /// # Safety
    /// Caller holds `core`'s mainloop lock; `core` and `poll` must outlive `ThreadMq`.
    unsafe fn new(core: NonNull<pa_core>, poll: &RtPoll) -> Result<Self, i32> {
        let raw = Box::into_raw(Box::<pa_thread_mq>::new_uninit()).cast::<pa_thread_mq>();
        // SAFETY: `raw` points to valid writable storage for `pa_thread_mq`; `core` and `poll`
        // are live.
        let rc = unsafe { pa_thread_mq_init(raw, (*core.as_ptr()).mainloop, poll.as_ptr()) };
        if rc < 0 {
            // SAFETY: `pa_thread_mq_init` failed so reclaim the uninitialized heap allocation.
            unsafe { drop(Box::from_raw(raw.cast::<MaybeUninit<pa_thread_mq>>())) };
            return Err(libc::ENOMEM);
        }
        // SAFETY: `Box::into_raw` is always non-null and `pa_thread_mq_init` initialized `*raw`.
        Ok(Self(unsafe { NonNull::new_unchecked(raw) }))
    }

    fn as_ptr(&self) -> *mut pa_thread_mq {
        self.0.as_ptr()
    }

    fn inq(&self) -> *mut pa_asyncmsgq {
        // SAFETY: `self.0` was initialized by `pa_thread_mq_init` and stays live until `Drop`.
        unsafe { (*self.0.as_ptr()).inq }
    }

    fn outq(&self) -> *mut pa_asyncmsgq {
        // SAFETY: `self.0` was initialized by `pa_thread_mq_init` and stays live until `Drop`.
        unsafe { (*self.0.as_ptr()).outq }
    }
}

impl Drop for ThreadMq {
    fn drop(&mut self) {
        // SAFETY: The sink thread has joined and `RtPoll` drops after `ThreadMq`.
        unsafe {
            pa_thread_mq_done(self.0.as_ptr());
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

struct PaSinkHandle(NonNull<pa_sink>);

impl PaSinkHandle {
    /// # Safety
    /// Caller holds `core`'s mainloop lock and `core` outlives `PaSinkHandle`.
    unsafe fn create(core: NonNull<pa_core>) -> Result<Self, i32> {
        let core = core.as_ptr();
        let mut data = MaybeUninit::<pa_sink_new_data>::uninit();
        let data = data.as_mut_ptr();
        // SAFETY: These PA initializers fill caller-owned structures; `pa_sink_new` copies them.
        let sink = unsafe {
            (*core).default_sample_spec = pa_sample_spec {
                format: pa_sample_format_PA_SAMPLE_FLOAT32LE,
                rate: RATE,
                channels: 2,
            };
            pa_channel_map_init_stereo(&raw mut (*core).default_channel_map);
            pa_sink_new_data_init(data);
            (*data).driver = c"asl-oboe".as_ptr();
            pa_sink_new_data_set_name(data, c"asl_output".as_ptr());
            pa_sink_new_data_set_sample_spec(data, &raw const (*core).default_sample_spec);
            pa_sink_new_data_set_channel_map(data, &raw const (*core).default_channel_map);
            pa_proplist_sets(
                (*data).proplist,
                c"device.description".as_ptr(),
                c"ASL Audio".as_ptr(),
            );
            let sink = pa_sink_new(
                core,
                data,
                pa_sink_flags_PA_SINK_LATENCY | pa_sink_flags_PA_SINK_HARDWARE,
            );
            pa_sink_new_data_done(data);
            NonNull::new(sink)
        };
        sink.map(Self).ok_or(libc::EIO)
    }

    fn as_ptr(&self) -> *mut pa_sink {
        self.0.as_ptr()
    }
}

impl Drop for PaSinkHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `pa_sink_new`; if linked, `Sink::drop` already unlinked
        // it and joined the sink I/O thread.
        unsafe {
            pa_object_unref(self.0.as_ptr().cast());
        }
    }
}

struct SinkIo {
    // Field drop order: `mq` -> `sink` -> `poll` after `Sink::drop` unlinks the sink and joins the
    // I/O thread.
    mq: ThreadMq,
    sink: PaSinkHandle,
    poll: RtPoll,
    latency: AtomicU64,
    drain_on_shutdown: AtomicBool,
    focus: Cell<FocusMode>,
    activity: Cell<Option<ActivitySender>>,
}

struct PinnedSinkIo(NonNull<SinkIo>);

impl PinnedSinkIo {
    fn new(io: SinkIo) -> Self {
        let raw = Box::into_raw(Box::new(io));
        // SAFETY: `Box::into_raw` always returns a non-null pointer.
        Self(unsafe { NonNull::new_unchecked(raw) })
    }

    fn as_ptr(&self) -> *mut SinkIo {
        self.0.as_ptr()
    }
}

impl Deref for PinnedSinkIo {
    type Target = SinkIo;

    fn deref(&self) -> &Self::Target {
        // SAFETY: `self.0` stays live and immutable-by-contract until `PinnedSinkIo::drop`.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for PinnedSinkIo {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `Box::into_raw`; `Sink::drop` has already unlinked the sink
        // and joined the I/O thread before this field drops.
        unsafe {
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

pub(super) struct Sink {
    thread: NonNull<pa_thread>,
    io: PinnedSinkIo,
}

impl Sink {
    /// # Safety
    /// The caller owns the Core's mainloop lock and the Core outlives the sink.
    pub(super) unsafe fn new(
        core: NonNull<pa_core>,
        activity: ActivitySender,
    ) -> Result<Self, i32> {
        let poll = RtPoll::new()?;
        // SAFETY: Caller holds `core`'s mainloop lock; `poll` outlives `mq` both on error and inside
        // `SinkIo`.
        let mq = unsafe { ThreadMq::new(core, &poll)? };
        // SAFETY: Caller holds `core`'s mainloop lock and `core` outlives the sink.
        let sink = unsafe { PaSinkHandle::create(core)? };
        let io = PinnedSinkIo::new(SinkIo {
            mq,
            sink,
            poll,
            latency: AtomicU64::new(0),
            drain_on_shutdown: AtomicBool::new(false),
            focus: Cell::new(FocusMode::Suspend),
            activity: Cell::new(Some(activity)),
        });
        let userdata = io.as_ptr().cast::<c_void>();
        // SAFETY: `io` has a stable heap address for the lifetime of `Sink`; `pa_sink_put` is only
        // invoked after the I/O thread has started.
        let thread = unsafe {
            let raw_sink = io.sink.as_ptr();
            (*raw_sink).userdata = userdata;
            (*raw_sink).parent.process_msg = Some(SinkIo::process_message);
            pa_sink_set_asyncmsgq(raw_sink, io.mq.inq());
            pa_sink_set_rtpoll(raw_sink, io.poll.as_ptr());
            pa_sink_set_max_rewind(raw_sink, 0);
            pa_sink_set_max_request(raw_sink, MAX_REQUEST_FRAMES * FRAME_BYTES);
            pa_sink_set_fixed_latency(raw_sink, 20_000);
            let thread = NonNull::new(pa_thread_new(
                c"rosetta-sink".as_ptr(),
                Some(SinkIo::thread_main),
                userdata,
            ))
            .ok_or(libc::EAGAIN)?;
            pa_sink_put(raw_sink);
            thread
        };
        Ok(Self { thread, io })
    }

    pub(super) fn set_focus(&self, mode: FocusMode) {
        let encoded = match mode {
            FocusMode::Suspend => 0,
            FocusMode::Duck => 1,
            FocusMode::Play => 2,
        };
        // SAFETY: post retains the sink until its I/O thread receives the message.
        // Teardown sends shutdown to the same queue after unlinking the sink.
        unsafe {
            pa_asyncmsgq_post(
                self.io.mq.inq(),
                self.io.sink.as_ptr().cast(),
                SET_FOCUS,
                ptr::null(),
                encoded,
                ptr::null(),
                None,
            );
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // SAFETY: The owner holds the mainloop lock. Unlink detaches clients, shutdown wakes the
        // I/O poll immediately (interrupting any Oboe retry backoff timer), and `pa_thread_free`
        // joins before `self.io` drops `mq` -> `sink` -> `poll`.
        unsafe {
            let raw_sink = self.io.sink.as_ptr();
            // PA forgets its suspension cause on unlink. Preserve the last control
            // state so normal exit can finish queued audio and host pause stays immediate.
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

impl SinkIo {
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
                    .write(io.as_ref().latency.load(Ordering::Relaxed) as i64);
                return 0;
            }
            if code == SET_FOCUS {
                let Some(io) = NonNull::new((*sink).userdata.cast::<Self>()) else {
                    return -1;
                };
                let mode = match offset {
                    1 => FocusMode::Duck,
                    2 => FocusMode::Play,
                    _ => FocusMode::Suspend,
                };
                io.as_ref().focus.set(mode);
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
        // SAFETY: The owner pins `SinkIo` until it joins this PA thread.
        let io = unsafe { io_ptr.as_ref() };
        // SAFETY: install stores this queue in thread-local state until the PA thread exits.
        unsafe { pa_thread_mq_install(io.mq.as_ptr()) };
        let mut activity = io.activity.take();
        let mut playback = Playback::new(RATE);
        let mut demand = false;
        let result = io.run(&mut playback, &mut demand, activity.as_mut());
        if result.is_ok()
            && io.drain_on_shutdown.load(Ordering::Acquire)
            && io.focus.get() != FocusMode::Suspend
            && let Some(remaining) = playback.pump(false, false, |_| {})
        {
            // After PA acknowledges the final client drain, Android can still own queued
            // frames. The callback continues while the producer waits once at teardown.
            std::thread::sleep(remaining.min(MAX_TAIL));
        }
        drop(playback);
        if let Some(mut activity) = activity {
            if demand {
                activity.set(false);
            }
            activity.close();
        }
        if let Err(error) = result {
            let _ = writeln!(std::io::stderr().lock(), "rosetta audio output: {error}");
            io.latency.store(0, Ordering::Relaxed);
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
        demand: &mut bool,
        mut activity: Option<&mut ActivitySender>,
    ) -> Result<(), String> {
        loop {
            let raw_sink = self.sink.as_ptr();
            // SAFETY: Only this PA I/O thread reads `thread_info` and services rewind requests.
            let state = unsafe {
                if (*raw_sink).thread_info.rewind_requested {
                    pa_sink_process_rewind(raw_sink, 0);
                }
                (*raw_sink).thread_info.state
            };
            let active = state == pa_sink_state_PA_SINK_RUNNING;
            let focus = self.focus.get();
            let paused = focus == FocusMode::Suspend
                || state == pa_sink_state_PA_SINK_SUSPENDED
                || (state == pa_sink_state_PA_SINK_UNLINKED
                    && !self.drain_on_shutdown.load(Ordering::Acquire));
            let interval = playback.pump(active, paused, |samples| {
                self.render(samples);
                if focus == FocusMode::Duck {
                    for sample in samples {
                        *sample *= 0.2;
                    }
                }
            });
            let needed = active || (!paused && interval.is_some());
            if *demand != needed {
                *demand = needed;
                if let Some(activity) = activity.as_deref_mut() {
                    activity.set(needed);
                }
            }
            self.latency
                .store(playback.latency_micros(), Ordering::Relaxed);
            // SAFETY: The queue and timer belong to the same poll and remain live throughout `run`.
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
