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
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

const RATE: u32 = 48_000;
const FRAME_BYTES: usize = 2 * size_of::<f32>();
const MAX_REQUEST_FRAMES: usize = 1024;
const OUTPUT_FAILED: i32 = pa_sink_message_PA_SINK_MESSAGE_MAX as i32;

const SET_FOCUS: i32 = OUTPUT_FAILED + 1;

pub(super) struct Sink {
    io: Box<SinkIo>,
    thread: *mut pa_thread,
}

struct SinkIo {
    sink: *mut pa_sink,
    mq: Box<pa_thread_mq>,
    poll: *mut pa_rtpoll,
    latency: AtomicU64,
    drain_on_shutdown: AtomicBool,
    focus: Cell<FocusMode>,
    activity: Cell<Option<ActivitySender>>,
}

impl Sink {
    /// # Safety
    /// The caller owns the Core's mainloop lock and the Core outlives the sink.
    pub(super) unsafe fn new(core: *mut pa_core, activity: ActivitySender) -> Result<Self, i32> {
        // SAFETY: the queue is allocated at its final address before its events capture it.
        unsafe {
            let poll = pa_rtpoll_new();
            let mut mq = Box::<pa_thread_mq>::new_uninit();
            if pa_thread_mq_init(mq.as_mut_ptr(), (*core).mainloop, poll) < 0 {
                pa_rtpoll_free(poll);
                return Err(libc::ENOMEM);
            }
            let mut owner = Self {
                io: Box::new(SinkIo {
                    sink: ptr::null_mut(),
                    mq: mq.assume_init(),
                    poll,
                    latency: AtomicU64::new(0),
                    drain_on_shutdown: AtomicBool::new(false),
                    focus: Cell::new(FocusMode::Suspend),
                    activity: Cell::new(Some(activity)),
                }),
                thread: ptr::null_mut(),
            };
            let sink = Self::create_sink(core);
            if sink.is_null() {
                return Err(libc::EIO);
            }
            owner.io.sink = sink;
            let userdata = ptr::from_mut(owner.io.as_mut()).cast();
            (*sink).userdata = userdata;
            (*sink).parent.process_msg = Some(SinkIo::process_message);
            pa_sink_set_asyncmsgq(sink, owner.io.mq.inq);
            pa_sink_set_rtpoll(sink, poll);
            pa_sink_set_max_rewind(sink, 0);
            pa_sink_set_max_request(sink, MAX_REQUEST_FRAMES * FRAME_BYTES);
            pa_sink_set_fixed_latency(sink, 20_000);
            owner.thread = pa_thread_new(
                c"rosetta-sink".as_ptr(),
                Some(SinkIo::thread_main),
                userdata,
            );
            if owner.thread.is_null() {
                return Err(libc::EAGAIN);
            }
            pa_sink_put(sink);
            Ok(owner)
        }
    }

    unsafe fn create_sink(core: *mut pa_core) -> *mut pa_sink {
        let mut data = MaybeUninit::<pa_sink_new_data>::uninit();
        let data = data.as_mut_ptr();
        // SAFETY: these PA initializers fill caller-owned structures. pa_sink_new copies their contents.
        unsafe {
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
            sink
        }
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
                self.io.mq.inq,
                self.io.sink.cast(),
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
        // SAFETY: the owner holds the mainloop lock. Unlink detaches clients, shutdown
        // wakes the I/O poll and pa_thread_free joins before userdata and queue are freed.
        unsafe {
            if !self.io.sink.is_null() {
                // PA forgets its suspension cause on unlink. Preserve the last control
                // state so normal exit can finish queued audio and host pause stays immediate.
                self.io.drain_on_shutdown.store(
                    (*self.io.sink).state != pa_sink_state_PA_SINK_SUSPENDED,
                    Ordering::Release,
                );
                pa_sink_unlink(self.io.sink);
            }
            if !self.thread.is_null() {
                pa_asyncmsgq_send(
                    self.io.mq.inq,
                    ptr::null_mut(),
                    PA_MESSAGE_SHUTDOWN,
                    ptr::null(),
                    0,
                    ptr::null(),
                );
                pa_thread_free(self.thread);
            }
            pa_thread_mq_done(self.io.mq.as_mut());
            if !self.io.sink.is_null() {
                pa_object_unref(self.io.sink.cast());
            }
            pa_rtpoll_free(self.io.poll);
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
        let sink = object.cast::<pa_sink>();
        // SAFETY: this handler is installed only on our live sink. PA owns the latency
        // destination for GET_LATENCY. OUTPUT_FAILED is dispatched on the control mainloop.
        unsafe {
            if code == pa_sink_message_PA_SINK_MESSAGE_GET_LATENCY as i32 {
                let io = &*(*sink).userdata.cast::<Self>();
                data.cast::<i64>()
                    .write(io.latency.load(Ordering::Relaxed) as i64);
                return 0;
            }
            if code == SET_FOCUS {
                let io = &*(*sink).userdata.cast::<Self>();
                let mode = match offset {
                    1 => FocusMode::Duck,
                    2 => FocusMode::Play,
                    _ => FocusMode::Suspend,
                };
                io.focus.set(mode);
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
        // SAFETY: the owner pins these objects until it joins this PA thread.
        let io = unsafe { &*userdata.cast::<Self>() };
        // SAFETY: install stores this queue in thread-local state until the PA thread exits.
        unsafe { pa_thread_mq_install(ptr::from_ref(io.mq.as_ref()).cast_mut()) };
        let mut activity = io.activity.take();
        let mut playback = Playback::new(RATE);
        let mut demand = false;
        let result = io.run(&mut playback, &mut demand, activity.as_mut());
        if result.is_ok()
            && io.drain_on_shutdown.load(Ordering::Acquire)
            && io.focus.get() != FocusMode::Suspend
        {
            // After PA acknowledges the final client drain, Android can still own queued
            // frames. The callback continues while the producer waits once at teardown.
            if let Ok(Some(remaining)) = playback.pump(false, false, |_| {}) {
                std::thread::sleep(remaining.min(MAX_TAIL));
            }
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
                    io.mq.outq,
                    io.sink.cast(),
                    OUTPUT_FAILED,
                    ptr::null(),
                    0,
                    ptr::null(),
                    None,
                );
                pa_asyncmsgq_wait_for(io.mq.inq, PA_MESSAGE_SHUTDOWN);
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
            // SAFETY: only this PA I/O thread reads thread_info and services rewind requests.
            let state = unsafe {
                if (*self.sink).thread_info.rewind_requested {
                    pa_sink_process_rewind(self.sink, 0);
                }
                (*self.sink).thread_info.state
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
            })?;
            let needed = active || (!paused && interval.is_some());
            if *demand != needed {
                *demand = needed;
                if let Some(activity) = activity.as_deref_mut() {
                    activity.set(needed);
                }
            }
            self.latency
                .store(playback.latency_micros(), Ordering::Relaxed);
            // SAFETY: the queue and timer belong to the same poll and remain live throughout run.
            let result = unsafe {
                if let Some(delay) = interval {
                    pa_rtpoll_set_timer_relative(self.poll, delay.as_micros() as u64);
                } else {
                    pa_rtpoll_set_timer_disabled(self.poll);
                }
                pa_rtpoll_run(self.poll)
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
        // SAFETY: Playback requests complete interleaved stereo frames. The fixed block
        // borrows this slice only until unref_fixed, which detaches any monitor references.
        unsafe {
            let length = size_of_val(samples);
            let pool = (*(*self.sink).core).mempool;
            let block = pa_memblock_new_fixed(pool, samples.as_mut_ptr().cast(), length, false);
            let mut target = pa_memchunk {
                memblock: block,
                index: 0,
                length,
            };
            pa_sink_render_into_full(self.sink, &mut target);
            pa_memblock_unref_fixed(block);
        }
    }
}
