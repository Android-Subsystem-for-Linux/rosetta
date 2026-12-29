//! Shared runtime state, UI event queue, and `ALooper`-backed `SOCK_SEQPACKET` channel with
//! on-demand `ALOOPER_EVENT_OUTPUT` flushing for non-droppable input packets.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use asl_foundation::sync::{CondvarUnpoisonExt, MutexUnpoisonExt};
use log::{debug, warn};
use rustix::net::{SendFlags, send};

use super::sys;
use crate::engine::InputEngine;
use crate::evdev::{OutboundPacketQueue, QueueEffect, SendOutcome};
use crate::ime::{ImeEditorConfig, TextInputSnapshot};
use crate::types::{DisplayInputEvent, PacketSink, UiEventSink};

const MAX_UI_QUEUE: usize = 256;

pub(crate) static DISPLAY_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
pub(crate) enum ActivityCmd {
    ShowSoftKeyboard(ImeEditorConfig),
    HideSoftKeyboard,
    SetImeEditorInfo(ImeEditorConfig),
}

pub(crate) struct EventQueue {
    state: Mutex<EventQueueState>,
    cv: Condvar,
}

struct EventQueueState {
    items: VecDeque<DisplayInputEvent>,
    closed: bool,
}

impl EventQueue {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(EventQueueState {
                items: VecDeque::with_capacity(32),
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    pub(crate) fn push(&self, ev: DisplayInputEvent) {
        let mut guard = self.state.lock_unpoison();
        if guard.closed {
            return;
        }
        if guard.items.len() >= MAX_UI_QUEUE {
            guard.items.pop_front();
        }
        guard.items.push_back(ev);
        self.cv.notify_one();
    }

    pub(crate) fn wait_next(&self) -> Option<DisplayInputEvent> {
        let mut guard = self.state.lock_unpoison();
        loop {
            if let Some(ev) = guard.items.pop_front() {
                return Some(ev);
            }
            if guard.closed {
                return None;
            }
            guard = self.cv.wait_unpoison(guard);
        }
    }

    pub(crate) fn close(&self) {
        let mut guard = self.state.lock_unpoison();
        guard.closed = true;
        self.cv.notify_all();
    }
}

pub(super) struct LooperHandle(pub(super) *mut sys::ALooper);

// SAFETY: `ALooper_wake`, `ALooper_addFd`, and `ALooper_removeFd` are explicitly thread-safe in
// the Android NDK; `clear_looper` unregisters any watched FD and clears the pointer before
// `android_main` exits so no thread ever dereferences a destroyed `ALooper`.
unsafe impl Send for LooperHandle {}

/// Manages the direct `SOCK_SEQPACKET` FD to `InputHub`, a bounded FIFO queue for non-droppable
/// packets encountering `EAGAIN`, and on-demand `ALOOPER_EVENT_OUTPUT` registration.
pub(crate) struct InputChannel {
    fd: Option<OwnedFd>,
    queue: OutboundPacketQueue,
    watched_fd: Option<RawFd>,
}

impl InputChannel {
    fn new() -> Self {
        Self {
            fd: None,
            queue: OutboundPacketQueue::new(),
            watched_fd: None,
        }
    }

    fn attach(&mut self, fd: OwnedFd, looper: &Mutex<Option<LooperHandle>>) {
        self.clear_and_unwatch(looper);
        self.fd = Some(fd);
    }

    fn detach(&mut self, looper: &Mutex<Option<LooperHandle>>) {
        self.clear_and_unwatch(looper);
    }

    fn send_packet(
        &mut self,
        bytes: &[u8],
        allow_queue: bool,
        looper: &Mutex<Option<LooperHandle>>,
    ) {
        let Some(fd) = self.fd.as_ref() else {
            return;
        };
        let effect = self
            .queue
            .send_with(bytes, allow_queue, |pkt| try_send_fd(fd, pkt));
        self.apply_effect(effect, looper);
    }

    fn flush_pending(&mut self, looper: &Mutex<Option<LooperHandle>>) {
        if self.queue.is_empty() {
            self.clear_write_watch(looper);
            return;
        }
        let Some(fd) = self.fd.as_ref() else {
            self.clear_and_unwatch(looper);
            return;
        };
        let effect = self.queue.flush_with(|pkt| try_send_fd(fd, pkt));
        self.apply_effect(effect, looper);
    }

    fn sync_watch_on_looper(&mut self, looper: *mut sys::ALooper) {
        if self.queue.is_empty() || self.watched_fd.is_some() {
            return;
        }
        let Some(fd) = self.fd.as_ref() else {
            return;
        };
        let raw_fd = fd.as_raw_fd();
        if add_write_watch(looper, raw_fd) {
            self.watched_fd = Some(raw_fd);
        }
    }

    fn unwatch_on_looper(&mut self, looper: *mut sys::ALooper) {
        if let Some(raw_fd) = self.watched_fd.take() {
            remove_write_watch(looper, raw_fd);
        }
    }

    fn apply_effect(&mut self, effect: QueueEffect, looper: &Mutex<Option<LooperHandle>>) {
        match effect {
            QueueEffect::Idle => self.clear_write_watch(looper),
            QueueEffect::NeedsWriteWatch => self.ensure_write_watch(looper),
            QueueEffect::DetachDeadFd => self.clear_and_unwatch(looper),
        }
    }

    fn ensure_write_watch(&mut self, looper: &Mutex<Option<LooperHandle>>) {
        let Some(fd) = self.fd.as_ref() else {
            return;
        };
        let raw_fd = fd.as_raw_fd();
        if self.watched_fd == Some(raw_fd) {
            return;
        }
        let guard = looper.lock_unpoison();
        if let Some(handle) = guard.as_ref()
            && !handle.0.is_null()
        {
            if let Some(prev_fd) = self.watched_fd.take() {
                remove_write_watch(handle.0, prev_fd);
            }
            if add_write_watch(handle.0, raw_fd) {
                self.watched_fd = Some(raw_fd);
            }
        }
    }

    fn clear_write_watch(&mut self, looper: &Mutex<Option<LooperHandle>>) {
        let Some(raw_fd) = self.watched_fd.take() else {
            return;
        };
        let guard = looper.lock_unpoison();
        if let Some(handle) = guard.as_ref()
            && !handle.0.is_null()
        {
            remove_write_watch(handle.0, raw_fd);
        }
    }

    fn clear_and_unwatch(&mut self, looper: &Mutex<Option<LooperHandle>>) {
        // Always remove the FD from `ALooper` before dropping `OwnedFd` so epoll never retains
        // a closed/reused descriptor.
        self.clear_write_watch(looper);
        self.queue.clear();
        self.fd = None;
    }
}

fn add_write_watch(looper: *mut sys::ALooper, raw_fd: RawFd) -> bool {
    // SAFETY: `looper` is protected by `RuntimeState::looper` and stays live while registered;
    // `callback` is `None` (`LOOPER_ID_USER` wakes `ALooper_pollOnce` directly) so no asynchronous
    // callback can outlive `ALooper_removeFd`.
    let rc = unsafe {
        sys::ALooper_addFd(
            looper,
            raw_fd,
            i32::from(sys::LOOPER_ID_USER),
            sys::ALOOPER_EVENT_OUTPUT as i32,
            None,
            ptr::null_mut(),
        )
    };
    rc == 1
}

fn remove_write_watch(looper: *mut sys::ALooper, raw_fd: RawFd) {
    // SAFETY: `looper` is live under `RuntimeState::looper` and `raw_fd` has not been closed yet.
    unsafe {
        sys::ALooper_removeFd(looper, raw_fd);
    }
}

fn try_send_fd(fd: &OwnedFd, bytes: &[u8]) -> SendOutcome {
    match send(fd, bytes, SendFlags::DONTWAIT | SendFlags::NOSIGNAL) {
        Ok(_) => SendOutcome::Sent,
        Err(err) if err == rustix::io::Errno::AGAIN || err == rustix::io::Errno::WOULDBLOCK => {
            SendOutcome::WouldBlock
        }
        Err(err) if err == rustix::io::Errno::MSGSIZE => {
            warn!(
                "display input packet ({} bytes) exceeded socket buffer size; dropping",
                bytes.len()
            );
            SendOutcome::TooLarge
        }
        Err(err) => {
            debug!("display input channel send failed ({err}); detaching dead fd");
            SendOutcome::Fatal
        }
    }
}

pub(crate) struct RuntimeInner {
    engine: InputEngine,
    channel: InputChannel,
    pub(crate) ui_queue: Option<Arc<EventQueue>>,
}

pub(crate) struct RuntimeState {
    // Lock order: `inner` -> `looper`. Never acquire `inner` while holding `looper`.
    pub(crate) inner: Mutex<RuntimeInner>,
    looper: Mutex<Option<LooperHandle>>,
    session_token: AtomicU64,
    pending_cmds: Mutex<VecDeque<ActivityCmd>>,
    pending_ime: Mutex<VecDeque<TextInputSnapshot>>,
}

impl RuntimeState {
    pub(crate) fn global() -> &'static Self {
        static INSTANCE: OnceLock<RuntimeState> = OnceLock::new();
        INSTANCE.get_or_init(|| Self {
            inner: Mutex::new(RuntimeInner {
                engine: InputEngine::new(),
                channel: InputChannel::new(),
                ui_queue: None,
            }),
            looper: Mutex::new(None),
            session_token: AtomicU64::new(0),
            pending_cmds: Mutex::new(VecDeque::new()),
            pending_ime: Mutex::new(VecDeque::new()),
        })
    }

    pub(crate) fn claim_session(&self, queue: Arc<EventQueue>) -> u64 {
        let mut guard = self.inner.lock_unpoison();
        let token = self.session_token.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(prev) = guard.ui_queue.replace(queue) {
            prev.close();
        }
        token
    }

    pub(crate) fn release_session(&self, token: u64) -> bool {
        self.session_token
            .compare_exchange(
                token,
                token.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub(super) fn set_looper(&self, looper: *mut sys::ALooper) {
        let mut inner = self.inner.lock_unpoison();
        let mut looper_guard = self.looper.lock_unpoison();
        if let Some(prev) = looper_guard.as_ref()
            && !prev.0.is_null()
        {
            inner.channel.unwatch_on_looper(prev.0);
        }
        *looper_guard = (!looper.is_null()).then_some(LooperHandle(looper));
        if let Some(next) = looper_guard.as_ref() {
            inner.channel.sync_watch_on_looper(next.0);
        }
    }

    pub(super) fn is_active_looper(&self, looper: *mut sys::ALooper) -> bool {
        !looper.is_null()
            && self
                .looper
                .lock_unpoison()
                .as_ref()
                .is_some_and(|handle| handle.0 == looper)
    }

    pub(super) fn clear_looper(&self, expected: *mut sys::ALooper) -> bool {
        let mut inner = self.inner.lock_unpoison();
        let mut looper_guard = self.looper.lock_unpoison();
        if looper_guard.as_ref().is_none_or(|h| h.0 != expected) {
            return false;
        }
        if let Some(prev) = looper_guard.take()
            && !prev.0.is_null()
        {
            inner.channel.unwatch_on_looper(prev.0);
        }
        true
    }

    pub(crate) fn wake_looper(&self) {
        let guard = self.looper.lock_unpoison();
        if let Some(handle) = guard.as_ref()
            && !handle.0.is_null()
        {
            // SAFETY: `looper` is protected by `self.looper` and cleared before `android_main`
            // exits; `ALooper_wake` is thread-safe.
            unsafe {
                sys::ALooper_wake(handle.0);
            }
        }
    }

    pub(crate) fn attach_input_channel(&self, fd: OwnedFd) {
        let mut guard = self.inner.lock_unpoison();
        guard.channel.attach(fd, &self.looper);
    }

    pub(crate) fn detach_input_channel(&self, now_ms: i64) {
        let mut guard = self.inner.lock_unpoison();
        let RuntimeInner {
            engine,
            channel,
            ui_queue,
            ..
        } = &mut *guard;
        {
            let mut pkt_sink = FdPacketSink {
                channel,
                looper: &self.looper,
                allow_queue: false,
            };
            let mut ui_sink = QueueUiSink { queue: ui_queue };
            engine.release_all(now_ms, &mut pkt_sink, &mut ui_sink);
        }
        channel.detach(&self.looper);
    }

    pub(super) fn flush_pending_packets(&self) {
        let mut guard = self.inner.lock_unpoison();
        guard.channel.flush_pending(&self.looper);
    }

    pub(crate) fn post_cmd(&self, cmd: ActivityCmd) {
        self.pending_cmds.lock_unpoison().push_back(cmd);
        self.wake_looper();
    }

    pub(super) fn push_ime_snapshot(&self, snap: TextInputSnapshot) {
        self.pending_ime.lock_unpoison().push_back(snap);
        self.wake_looper();
    }

    pub(super) fn drain_ime_snapshots(&self) -> Vec<TextInputSnapshot> {
        self.pending_ime.lock_unpoison().drain(..).collect()
    }

    pub(super) fn drain_cmds(&self) -> Vec<ActivityCmd> {
        self.pending_cmds.lock_unpoison().drain(..).collect()
    }

    pub(crate) fn with_engine<R>(
        &self,
        f: impl FnOnce(&mut InputEngine, &mut dyn PacketSink, &mut dyn UiEventSink) -> R,
    ) -> R {
        let mut guard = self.inner.lock_unpoison();
        let RuntimeInner {
            engine,
            channel,
            ui_queue,
            ..
        } = &mut *guard;
        let mut pkt_sink = FdPacketSink {
            channel,
            looper: &self.looper,
            allow_queue: true,
        };
        let mut ui_sink = QueueUiSink { queue: ui_queue };
        f(engine, &mut pkt_sink, &mut ui_sink)
    }

    /// Runs `f` against the engine and wakes `ALooper_pollOnce` whenever `f` arms a new timer
    /// deadline or shortens an existing one (used by UniFFI callers off the `android_main` thread).
    pub(crate) fn with_engine_waking<R>(
        &self,
        f: impl FnOnce(&mut InputEngine, &mut dyn PacketSink, &mut dyn UiEventSink) -> R,
    ) -> R {
        let (result, should_wake) = {
            let mut guard = self.inner.lock_unpoison();
            let before = guard.engine.next_deadline_ms();
            let RuntimeInner {
                engine,
                channel,
                ui_queue,
                ..
            } = &mut *guard;
            let mut pkt_sink = FdPacketSink {
                channel,
                looper: &self.looper,
                allow_queue: true,
            };
            let mut ui_sink = QueueUiSink { queue: ui_queue };
            let res = f(engine, &mut pkt_sink, &mut ui_sink);
            let after = engine.next_deadline_ms();
            let wake = matches!((before, after), (None, Some(_)))
                || matches!((before, after), (Some(b), Some(a)) if a < b);
            (res, wake)
        };
        if should_wake {
            self.wake_looper();
        }
        result
    }
}

struct FdPacketSink<'a> {
    channel: &'a mut InputChannel,
    looper: &'a Mutex<Option<LooperHandle>>,
    allow_queue: bool,
}

impl PacketSink for FdPacketSink<'_> {
    fn send_packet(&mut self, bytes: &[u8]) {
        self.channel
            .send_packet(bytes, self.allow_queue, self.looper);
    }
}

struct QueueUiSink<'a> {
    queue: &'a Option<Arc<EventQueue>>,
}

impl UiEventSink for QueueUiSink<'_> {
    fn emit_ui(&mut self, event: DisplayInputEvent) {
        if let Some(queue) = self.queue {
            queue.push(event);
        }
    }
}

pub(crate) fn monotonic_ms() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `timespec` for `CLOCK_MONOTONIC`.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    ts.tv_sec * 1_000 + ts.tv_nsec / 1_000_000
}
