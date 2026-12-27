use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    all(target_os = "android", feature = "pulse-server"),
    derive(uniffi::Enum)
)]
pub enum FocusMode {
    Suspend,
    Duck,
    Play,
}

const STATE_MODE_MASK: u8 = 0b0011;
const STATE_CLOSED_BIT: u8 = 0b0100;

/// Lock-free 2-bit state machine with an independent terminal `CLOSED` bit.
struct AtomicClosedState<M> {
    raw: AtomicU8,
    encode: fn(M) -> u8,
    decode: fn(u8) -> M,
}

impl<M: Copy> AtomicClosedState<M> {
    const fn new(initial_raw: u8, encode: fn(M) -> u8, decode: fn(u8) -> M) -> Self {
        Self {
            raw: AtomicU8::new(initial_raw),
            encode,
            decode,
        }
    }

    fn mode(&self) -> M {
        (self.decode)(self.raw.load(Ordering::Acquire) & STATE_MODE_MASK)
    }

    /// Transitions to `next` unless the terminal closed bit is latched.
    /// Returns `true` when the state actually changed.
    fn transition(&self, next: M) -> bool {
        let encoded = (self.encode)(next);
        self.raw
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                ((cur & STATE_CLOSED_BIT) == 0).then_some(encoded)
            })
            .is_ok_and(|prev| prev != encoded)
    }

    fn close_preserving_mode(&self) {
        self.raw.fetch_or(STATE_CLOSED_BIT, Ordering::AcqRel);
    }

    fn close_resetting_to(&self, mode: M) {
        self.raw
            .store(STATE_CLOSED_BIT | (self.encode)(mode), Ordering::Release);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureAuthMode {
    Unauthorized,
    Authorized,
    Denied,
}

/// Lock-free, shutdown-safe capture authorization state shared between `AudioServer`,
/// `SourceOutputHooks`, and `asl-source`.
///
/// Tracks `Unauthorized`, `Authorized`, and `Denied` independently of the terminal `CLOSED` bit so
/// `close()` blocks late authorization calls while allowing clean teardown.
pub(crate) struct CaptureAuth(AtomicClosedState<CaptureAuthMode>);

impl CaptureAuth {
    pub(crate) const fn new() -> Self {
        Self(AtomicClosedState::new(0, Self::encode, Self::decode))
    }

    pub(crate) fn mode(&self) -> CaptureAuthMode {
        self.0.mode()
    }

    /// Applies Kotlin's authorization decision (`true` -> `Authorized`, `false` -> `Denied`)
    /// unless closed. Returns `true` when the mode actually changed.
    pub(crate) fn set_authorized(&self, authorized: bool) -> bool {
        let mode = if authorized {
            CaptureAuthMode::Authorized
        } else {
            CaptureAuthMode::Denied
        };
        self.0.transition(mode)
    }

    /// Resets `Authorized` or `Denied` back to `Unauthorized` once `asl_input` returns to idle,
    /// preserving the terminal closed bit.
    pub(crate) fn reset_for_idle(&self) {
        let _ = self.0.transition(CaptureAuthMode::Unauthorized);
    }

    /// Latches the terminal closed state and revokes authorization immediately.
    pub(crate) fn close(&self) {
        self.0.close_resetting_to(CaptureAuthMode::Unauthorized);
    }

    fn encode(mode: CaptureAuthMode) -> u8 {
        match mode {
            CaptureAuthMode::Unauthorized => 0,
            CaptureAuthMode::Authorized => 1,
            CaptureAuthMode::Denied => 2,
        }
    }

    fn decode(raw: u8) -> CaptureAuthMode {
        match raw {
            1 => CaptureAuthMode::Authorized,
            2 => CaptureAuthMode::Denied,
            _ => CaptureAuthMode::Unauthorized,
        }
    }
}

/// Lock-free, shutdown-safe Android audio focus state shared between `AudioServer` and `asl-sink`.
///
/// The closed bit is tracked independently from the mode bits so `close()` blocks concurrent
/// `set()` calls while preserving the last active focus mode for shutdown tail draining.
pub(crate) struct FocusState(AtomicClosedState<FocusMode>);

impl FocusState {
    pub(crate) const fn new() -> Self {
        Self(AtomicClosedState::new(0, Self::encode, Self::decode))
    }

    pub(crate) fn mode(&self) -> FocusMode {
        self.0.mode()
    }

    /// Updates the focus mode unless closed. Returns `true` when the mode actually changed.
    pub(crate) fn set(&self, mode: FocusMode) -> bool {
        self.0.transition(mode)
    }

    /// Latches the terminal closed state while preserving the last active focus mode.
    pub(crate) fn close(&self) {
        self.0.close_preserving_mode();
    }

    fn encode(mode: FocusMode) -> u8 {
        match mode {
            FocusMode::Suspend => 0,
            FocusMode::Duck => 1,
            FocusMode::Play => 2,
        }
    }

    fn decode(raw: u8) -> FocusMode {
        match raw {
            1 => FocusMode::Duck,
            2 => FocusMode::Play,
            _ => FocusMode::Suspend,
        }
    }
}

/// Latest playback demand together with the monotonic stream-start generation so Android can
/// distinguish a newly started stream from an existing stream whose focus was previously lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    all(target_os = "android", feature = "pulse-server"),
    derive(uniffi::Record)
)]
pub struct PlaybackActivity {
    pub active: bool,
    pub generation: u64,
}

impl PlaybackActivity {
    pub(crate) const IDLE: Self = Self {
        active: false,
        generation: 0,
    };
}

/// Latest capture demand together with a monotonic activation generation so a rapid
/// `active -> idle -> active` transition (which resets `CaptureAuth` to `Unauthorized`) never
/// coalesces away re-authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    all(target_os = "android", feature = "pulse-server"),
    derive(uniffi::Record)
)]
pub struct CaptureDemand {
    pub active: bool,
    pub generation: u64,
}

impl CaptureDemand {
    pub(crate) const IDLE: Self = Self {
        active: false,
        generation: 0,
    };
}

/// Lock-free server idle state shared across the PulseAudio mainloop (client hooks), sink I/O
/// thread (playback demand including tail draining), and source I/O thread (capture demand).
pub(crate) struct ServerActivity {
    clients: AtomicU32,
    playback: AtomicBool,
    capture: AtomicBool,
}

impl ServerActivity {
    pub(crate) const fn new() -> Self {
        Self {
            clients: AtomicU32::new(0),
            playback: AtomicBool::new(false),
            capture: AtomicBool::new(false),
        }
    }

    pub(crate) fn set_clients(&self, count: u32) {
        self.clients.store(count, Ordering::Release);
    }

    pub(crate) fn set_playback_active(&self, active: bool) {
        self.playback.store(active, Ordering::Release);
    }

    pub(crate) fn set_capture_active(&self, active: bool) {
        self.capture.store(active, Ordering::Release);
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.clients.load(Ordering::Acquire) == 0
            && !self.playback.load(Ordering::Acquire)
            && !self.capture.load(Ordering::Acquire)
    }
}

pub(crate) trait DemandState: Copy + Eq {
    const IDLE: Self;
    fn is_active(self) -> bool;
    fn set_server_active(server: &ServerActivity, active: bool);
}

impl DemandState for PlaybackActivity {
    const IDLE: Self = Self::IDLE;

    fn is_active(self) -> bool {
        self.active
    }

    fn set_server_active(server: &ServerActivity, active: bool) {
        server.set_playback_active(active);
    }
}

impl DemandState for CaptureDemand {
    const IDLE: Self = Self::IDLE;

    fn is_active(self) -> bool {
        self.active
    }

    fn set_server_active(server: &ServerActivity, active: bool) {
        server.set_capture_active(active);
    }
}

/// Latest-state demand sender owned by a PA audio I/O thread (`asl-sink` or `asl-source`).
pub(crate) struct DemandSender<T: DemandState> {
    tx: Option<watch::Sender<T>>,
    server: Arc<ServerActivity>,
}

/// Async receiver delivering coalesced demand transitions and draining the final edge before
/// closing with `None`.
pub(crate) struct DemandReceiver<T: DemandState> {
    rx: watch::Receiver<T>,
    delivered: T,
}

pub(crate) type ActivitySender = DemandSender<PlaybackActivity>;
pub(crate) type ActivityReceiver = DemandReceiver<PlaybackActivity>;
pub(crate) type CaptureDemandSender = DemandSender<CaptureDemand>;
pub(crate) type CaptureDemandReceiver = DemandReceiver<CaptureDemand>;

pub(crate) fn channel(server: Arc<ServerActivity>) -> (ActivitySender, ActivityReceiver) {
    demand_channel(server)
}

pub(crate) fn capture_channel(
    server: Arc<ServerActivity>,
) -> (CaptureDemandSender, CaptureDemandReceiver) {
    demand_channel(server)
}

fn demand_channel<T: DemandState>(
    server: Arc<ServerActivity>,
) -> (DemandSender<T>, DemandReceiver<T>) {
    let (tx, rx) = watch::channel(T::IDLE);
    (
        DemandSender {
            tx: Some(tx),
            server,
        },
        DemandReceiver {
            rx,
            delivered: T::IDLE,
        },
    )
}

impl<T: DemandState> DemandSender<T> {
    pub(crate) fn set(&mut self, next: T) {
        T::set_server_active(&self.server, next.is_active());
        if let Some(tx) = &self.tx {
            tx.send_if_modified(|current| {
                if *current == next {
                    false
                } else {
                    *current = next;
                    true
                }
            });
        }
    }

    pub(crate) fn close(&mut self) {
        T::set_server_active(&self.server, false);
        self.tx.take();
    }
}

impl<T: DemandState> Drop for DemandSender<T> {
    fn drop(&mut self) {
        T::set_server_active(&self.server, false);
    }
}

impl<T: DemandState> DemandReceiver<T> {
    pub(crate) async fn next(&mut self) -> Option<T> {
        let delivered = self.delivered;
        match self.rx.wait_for(|&state| state != delivered).await {
            Ok(guard) => {
                let next = *guard;
                self.delivered = next;
                Some(next)
            }
            Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    #[tokio::test(flavor = "current_thread")]
    async fn delivers_transitions_generation_bumps_and_drains_before_close() {
        let server = Arc::new(ServerActivity::new());
        let (mut tx, mut rx) = channel(Arc::clone(&server));
        assert!(server.is_idle());

        // Pending before any state change.
        {
            let mut fut = pin!(rx.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
        }

        let first = PlaybackActivity {
            active: true,
            generation: 1,
        };
        tx.set(first);
        assert!(!server.is_idle());
        assert_eq!(rx.next().await, Some(first));

        // Same `active = true` with a newer `generation` passes through.
        let second = PlaybackActivity {
            active: true,
            generation: 2,
        };
        tx.set(second);
        assert_eq!(rx.next().await, Some(second));

        // Rapid false -> same state coalesces to the already-delivered value.
        tx.set(PlaybackActivity {
            active: false,
            generation: 2,
        });
        assert!(server.is_idle());
        tx.set(second);
        assert!(!server.is_idle());
        {
            let mut fut = pin!(rx.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
        }

        // Shutdown flushes the trailing inactive edge before ending the stream with None.
        let stopped = PlaybackActivity {
            active: false,
            generation: 2,
        };
        tx.set(stopped);
        tx.close();
        assert!(server.is_idle());
        assert_eq!(rx.next().await, Some(stopped));
        assert_eq!(rx.next().await, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn close_without_pending_transition_ends_immediately() {
        let server = Arc::new(ServerActivity::new());
        let (mut tx, mut rx) = channel(Arc::clone(&server));
        tx.close();
        assert!(server.is_idle());
        assert_eq!(rx.next().await, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn capture_demand_preserves_generation_across_rapid_reactivation_and_drains_on_close() {
        let server = Arc::new(ServerActivity::new());
        let (mut tx, mut rx) = capture_channel(Arc::clone(&server));
        assert!(server.is_idle());

        let first = CaptureDemand {
            active: true,
            generation: 1,
        };
        tx.set(first);
        assert!(!server.is_idle());
        assert_eq!(rx.next().await, Some(first));

        // Rapid idle -> active bumps generation so re-authorization is never coalesced away.
        tx.set(CaptureDemand {
            active: false,
            generation: 1,
        });
        assert!(server.is_idle());
        let second = CaptureDemand {
            active: true,
            generation: 2,
        };
        tx.set(second);
        assert!(!server.is_idle());
        assert_eq!(rx.next().await, Some(second));

        // Shutdown flushes the trailing inactive edge before closing with None.
        let stopped = CaptureDemand {
            active: false,
            generation: 2,
        };
        tx.set(stopped);
        tx.close();
        assert!(server.is_idle());
        assert_eq!(rx.next().await, Some(stopped));
        assert_eq!(rx.next().await, None);
    }

    #[test]
    fn server_activity_requires_zero_clients_and_inactive_streams_for_idle() {
        let server = ServerActivity::new();
        assert!(server.is_idle());

        server.set_clients(1);
        assert!(!server.is_idle());
        server.set_playback_active(true);
        assert!(!server.is_idle());
        // Client disconnects while Oboe tail playback is still draining.
        server.set_clients(0);
        assert!(!server.is_idle());
        server.set_playback_active(false);
        assert!(server.is_idle());

        server.set_capture_active(true);
        assert!(!server.is_idle());
        server.set_capture_active(false);
        assert!(server.is_idle());
    }

    #[test]
    fn focus_state_ignores_updates_after_close_and_preserves_last_mode() {
        let focus = FocusState::new();
        assert_eq!(focus.mode(), FocusMode::Suspend);
        assert!(!focus.set(FocusMode::Suspend));
        assert!(focus.set(FocusMode::Play));
        assert_eq!(focus.mode(), FocusMode::Play);
        assert!(!focus.set(FocusMode::Play));
        assert!(focus.set(FocusMode::Duck));
        assert_eq!(focus.mode(), FocusMode::Duck);

        focus.close();
        assert_eq!(focus.mode(), FocusMode::Duck);
        assert!(!focus.set(FocusMode::Suspend));
        assert!(!focus.set(FocusMode::Play));
        assert_eq!(focus.mode(), FocusMode::Duck);
    }

    #[test]
    fn capture_auth_transitions_reset_for_idle_and_latches_close() {
        let auth = CaptureAuth::new();
        assert_eq!(auth.mode(), CaptureAuthMode::Unauthorized);

        assert!(auth.set_authorized(true));
        assert_eq!(auth.mode(), CaptureAuthMode::Authorized);
        assert!(!auth.set_authorized(true));

        assert!(auth.set_authorized(false));
        assert_eq!(auth.mode(), CaptureAuthMode::Denied);
        assert!(!auth.set_authorized(false));

        auth.reset_for_idle();
        assert_eq!(auth.mode(), CaptureAuthMode::Unauthorized);

        assert!(auth.set_authorized(true));
        auth.close();
        assert_eq!(auth.mode(), CaptureAuthMode::Unauthorized);
        assert!(!auth.set_authorized(false));
        assert!(!auth.set_authorized(true));
        auth.reset_for_idle();
        assert_eq!(auth.mode(), CaptureAuthMode::Unauthorized);
    }
}
