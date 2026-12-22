//! P2P D-Bus reconnect loop (`dev.asl.DisplayAgent1`) between guest `asl-guest-agent`
//! and host `AgentBridge`, preserving sticky guest state and occlusion across reconnects.

use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};

use asl_dbus_contracts::agent::{
    ClipboardPayload, DisplayAgentProxy, DisplayConfig, GuestMessage, HostEvent, ImeOcclusion,
    ImeState, ImeUpdate, SafeArea,
};
use futures_core::Stream;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use zbus::connection::AuthMechanism;

#[derive(Default)]
struct StickyGuestState {
    ime_state: Option<ImeState>,
    idle_inhibit: Option<bool>,
    output_manager: Option<bool>,
    ime_insets: Option<bool>,
    safe_area_support: Option<bool>,
    pending_msg: Option<GuestMessage>,
}

impl StickyGuestState {
    fn record(&mut self, msg: &GuestMessage) {
        match msg {
            GuestMessage::ImeState(st) => self.ime_state = Some(st.clone()),
            GuestMessage::IdleInhibit(v) => self.idle_inhibit = Some(*v),
            GuestMessage::OutputManagerState(v) => self.output_manager = Some(*v),
            GuestMessage::ImeInsetsState(v) => self.ime_insets = Some(*v),
            GuestMessage::SafeAreaSupport(v) => self.safe_area_support = Some(*v),
            GuestMessage::ClipboardChanged(_) | GuestMessage::ManualImeToggle(_) => {}
        }
    }

    async fn replay(&mut self, proxy: &DisplayAgentProxy<'_>) -> zbus::Result<()> {
        if let Some(ref st) = self.ime_state {
            dispatch_guest_msg(proxy, GuestMessage::ImeState(st.clone())).await?;
        }
        if let Some(v) = self.idle_inhibit {
            proxy.set_idle_inhibit(v).await?;
        }
        if let Some(v) = self.output_manager {
            proxy.report_output_manager(v).await?;
        }
        if let Some(v) = self.ime_insets {
            proxy.report_ime_insets(v).await?;
        }
        if let Some(v) = self.safe_area_support {
            proxy.report_safe_area_support(v).await?;
        }
        if let Some(msg) = self.pending_msg.take()
            && let Err(err) = dispatch_guest_msg(proxy, msg.clone()).await
        {
            self.pending_msg = Some(msg);
            return Err(err);
        }
        Ok(())
    }
}

pub(crate) async fn run_host_client_loop(
    path: PathBuf,
    mut out_rx: mpsc::UnboundedReceiver<GuestMessage>,
    in_tx: mpsc::UnboundedSender<HostEvent>,
) {
    let mut sticky = StickyGuestState::default();
    loop {
        let started = Instant::now();
        if let Ok(conn) = connect_p2p(&path).await {
            if !pump_connection(conn, &mut out_rx, &in_tx, &mut sticky).await {
                return;
            }
            if started.elapsed() >= Duration::from_secs(1) {
                continue;
            }
        }
        if !sleep_or_drain(&mut out_rx, &mut sticky, Duration::from_millis(250)).await {
            return;
        }
    }
}

async fn sleep_or_drain(
    out_rx: &mut mpsc::UnboundedReceiver<GuestMessage>,
    sticky: &mut StickyGuestState,
    delay: Duration,
) -> bool {
    let timer = tokio::time::sleep(delay);
    tokio::pin!(timer);
    loop {
        tokio::select! {
            biased;
            next = out_rx.recv() => match next {
                Some(msg) => {
                    sticky.record(&msg);
                    if matches!(msg, GuestMessage::ClipboardChanged(_) | GuestMessage::ManualImeToggle(_)) {
                        sticky.pending_msg = Some(msg);
                    }
                }
                None => return false,
            },
            () = &mut timer => return true,
        }
    }
}

async fn connect_p2p(path: &Path) -> zbus::Result<zbus::Connection> {
    let stream = UnixStream::connect(path).await?;
    let std_stream = stream.into_std()?;
    zbus::connection::Builder::unix_stream(std_stream)
        .p2p()
        .auth_mechanism(AuthMechanism::Anonymous)
        .build()
        .await
}

async fn next_stream_item<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

async fn sync_initial_state(
    proxy: &DisplayAgentProxy<'_>,
    in_tx: &mpsc::UnboundedSender<HostEvent>,
    sticky: &mut StickyGuestState,
) -> zbus::Result<()> {
    let (has_cfg, width, height, refresh_mhz, scale, ime_occ, top, bottom, left, right) =
        proxy.get_initial_state().await?;
    if has_cfg {
        let _ = in_tx.send(HostEvent::DisplayConfig(DisplayConfig {
            width,
            height,
            refresh_mhz,
            scale: scale as f32,
        }));
    }
    // Always sync occlusion (including 0.0) so a keyboard dismissed while disconnected clears guest insets.
    let _ = in_tx.send(HostEvent::ImeOcclusion(ImeOcclusion {
        bottom_fraction: ime_occ as f32,
    }));
    let _ = in_tx.send(HostEvent::SafeArea(SafeArea {
        top,
        bottom,
        left,
        right,
    }));
    sticky.replay(proxy).await
}

async fn pump_connection(
    conn: zbus::Connection,
    out_rx: &mut mpsc::UnboundedReceiver<GuestMessage>,
    in_tx: &mpsc::UnboundedSender<HostEvent>,
    sticky: &mut StickyGuestState,
) -> bool {
    let Ok(proxy) = DisplayAgentProxy::new(&conn).await else {
        return true;
    };
    let (Ok(mut ime_s), Ok(mut clip_s), Ok(mut cfg_s), Ok(mut occ_s), Ok(mut safe_s)) = (
        proxy.receive_ime_update().await,
        proxy.receive_clipboard_set().await,
        proxy.receive_display_config().await,
        proxy.receive_ime_occlusion().await,
        proxy.receive_safe_area().await,
    ) else {
        return true;
    };
    if sync_initial_state(&proxy, in_tx, sticky).await.is_err() {
        return true;
    }

    loop {
        tokio::select! {
            biased;
            next = out_rx.recv() => match next {
                Some(msg) => {
                    sticky.record(&msg);
                    if dispatch_guest_msg(&proxy, msg.clone()).await.is_err() {
                        if matches!(msg, GuestMessage::ClipboardChanged(_) | GuestMessage::ManualImeToggle(_)) {
                            sticky.pending_msg = Some(msg);
                        }
                        return true;
                    }
                }
                None => return false,
            },
            sig = next_stream_item(&mut ime_s) => {
                let Some(sig) = sig else { return true };
                if let Ok(a) = sig.args() {
                    let _ = in_tx.send(HostEvent::ImeUpdate(ImeUpdate {
                        preedit_text: a.preedit_text,
                        commit_text: a.commit_text,
                        clear_preedit: a.clear_preedit,
                        delete_before_utf16: a.delete_before_utf16,
                        delete_after_utf16: a.delete_after_utf16,
                    }));
                }
            },
            sig = next_stream_item(&mut clip_s) => {
                let Some(sig) = sig else { return true };
                if let Ok(a) = sig.args() {
                    let _ = in_tx.send(HostEvent::ClipboardSet(ClipboardPayload {
                        mime_type: a.mime_type,
                        data: a.data,
                    }));
                }
            },
            sig = next_stream_item(&mut cfg_s) => {
                let Some(sig) = sig else { return true };
                if let Ok(a) = sig.args() {
                    let _ = in_tx.send(HostEvent::DisplayConfig(DisplayConfig {
                        width: a.width,
                        height: a.height,
                        refresh_mhz: a.refresh_mhz,
                        scale: a.scale as f32,
                    }));
                }
            },
            sig = next_stream_item(&mut occ_s) => {
                let Some(sig) = sig else { return true };
                if let Ok(a) = sig.args() {
                    let _ = in_tx.send(HostEvent::ImeOcclusion(ImeOcclusion {
                        bottom_fraction: a.bottom_fraction as f32,
                    }));
                }
            },
            sig = next_stream_item(&mut safe_s) => {
                let Some(sig) = sig else { return true };
                if let Ok(a) = sig.args() {
                    let _ = in_tx.send(HostEvent::SafeArea(SafeArea {
                        top: a.top,
                        bottom: a.bottom,
                        left: a.left,
                        right: a.right,
                    }));
                }
            },
        }
    }
}

async fn dispatch_guest_msg(proxy: &DisplayAgentProxy<'_>, msg: GuestMessage) -> zbus::Result<()> {
    match msg {
        GuestMessage::ImeState(st) => {
            proxy
                .report_ime_state(
                    st.active,
                    f64::from(st.cursor_x),
                    f64::from(st.cursor_y),
                    f64::from(st.cursor_w),
                    f64::from(st.cursor_h),
                    st.content_purpose,
                    st.content_hint,
                    st.has_cursor_rect,
                )
                .await
        }
        GuestMessage::ClipboardChanged(cb) => proxy.report_clipboard(cb.mime_type, cb.data).await,
        GuestMessage::IdleInhibit(v) => proxy.set_idle_inhibit(v).await,
        GuestMessage::ManualImeToggle(v) => proxy.toggle_manual_ime(v).await,
        GuestMessage::OutputManagerState(v) => proxy.report_output_manager(v).await,
        GuestMessage::ImeInsetsState(v) => proxy.report_ime_insets(v).await,
        GuestMessage::SafeAreaSupport(v) => proxy.report_safe_area_support(v).await,
    }
}
