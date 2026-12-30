//! Unified Wayland data-control clipboard bridge supporting both `ext_data_control_v1`
//! (preferred) and `zwlr_data_control_v1` (fallback) with non-blocking pipe I/O driven directly
//! inside the Wayland `poll()` event loop (zero per-transfer OS threads).

use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;
use tokio::sync::mpsc;
use wayland_client::protocol::wl_seat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

use super::WlState;
use crate::proto::{
    ClipboardPayload, GuestMessage, HostEvent, MAX_CLIPBOARD_BYTES, WakeReceiver,
    make_clipboard_changed, poll_fd_with_wake,
};

const TEXT_MIMES: &[&str] = &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
const CLIPBOARD_IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING_READS: usize = 8;
const MAX_PENDING_WRITES: usize = 16;

enum ActiveControl {
    None,
    Ext {
        dev: ExtDataControlDeviceV1,
        src: Option<ExtDataControlSourceV1>,
    },
    Wlr {
        dev: ZwlrDataControlDeviceV1,
        src: Option<ZwlrDataControlSourceV1>,
    },
}

struct PendingRead {
    fd: OwnedFd,
    mime: String,
    buf: Vec<u8>,
    last_host: Vec<u8>,
    deadline: Instant,
}

struct PendingWrite {
    fd: OwnedFd,
    data: Vec<u8>,
    offset: usize,
    deadline: Instant,
}

enum WriteStep {
    Pending,
    Done,
}

pub(super) struct ClipboardState {
    ext_mgr: Option<ExtDataControlManagerV1>,
    wlr_mgr: Option<ZwlrDataControlManagerV1>,
    active: ActiveControl,
    offers: HashMap<u32, Vec<String>>,
    our_clipboard: Option<(String, Vec<u8>)>,
    last_host_clip: Vec<u8>,
    pending_reads: Vec<PendingRead>,
    pending_writes: Vec<PendingWrite>,
}

impl ClipboardState {
    pub fn new() -> Self {
        Self {
            ext_mgr: None,
            wlr_mgr: None,
            active: ActiveControl::None,
            offers: HashMap::new(),
            our_clipboard: None,
            last_host_clip: Vec::new(),
            pending_reads: Vec::new(),
            pending_writes: Vec::new(),
        }
    }

    pub fn has_ext_mgr(&self) -> bool {
        self.ext_mgr.is_some()
    }

    pub fn has_wlr_mgr(&self) -> bool {
        self.wlr_mgr.is_some()
    }

    pub fn set_ext_mgr(&mut self, mgr: ExtDataControlManagerV1) {
        self.ext_mgr = Some(mgr);
    }

    pub fn set_wlr_mgr(&mut self, mgr: ZwlrDataControlManagerV1) {
        self.wlr_mgr = Some(mgr);
    }

    pub fn bind_for_seat(&mut self, seat: &wl_seat::WlSeat, qh: &QueueHandle<WlState>) {
        if !matches!(self.active, ActiveControl::None) {
            return;
        }
        if let Some(mgr) = self.ext_mgr.as_ref() {
            self.active = ActiveControl::Ext {
                dev: mgr.get_data_device(seat, qh, ()),
                src: None,
            };
        } else if let Some(mgr) = self.wlr_mgr.as_ref() {
            self.active = ActiveControl::Wlr {
                dev: mgr.get_data_device(seat, qh, ()),
                src: None,
            };
        }
    }

    pub fn apply_host_clipboard(&mut self, cb: ClipboardPayload, qh: &QueueHandle<WlState>) {
        if cb.data == self.last_host_clip && self.our_clipboard.is_some() {
            return;
        }
        self.last_host_clip.clone_from(&cb.data);
        let mime = if cb.mime_type.is_empty() {
            "text/plain;charset=utf-8".to_owned()
        } else {
            cb.mime_type
        };
        self.our_clipboard = Some((mime.clone(), cb.data));

        let mut offer_mimes = vec![mime.clone()];
        if mime.starts_with("text/plain") {
            for &extra in TEXT_MIMES {
                if extra != mime {
                    offer_mimes.push(extra.to_owned());
                }
            }
        }

        match &mut self.active {
            ActiveControl::Ext { dev, src } => {
                if let Some(mgr) = self.ext_mgr.as_ref() {
                    let new_src = mgr.create_data_source(qh, ());
                    for m in offer_mimes {
                        new_src.offer(m);
                    }
                    dev.set_selection(Some(&new_src));
                    *src = Some(new_src);
                }
            }
            ActiveControl::Wlr { dev, src } => {
                if let Some(mgr) = self.wlr_mgr.as_ref() {
                    let new_src = mgr.create_data_source(qh, ());
                    for m in offer_mimes {
                        new_src.offer(m);
                    }
                    dev.set_selection(Some(&new_src));
                    *src = Some(new_src);
                }
            }
            ActiveControl::None => {}
        }
    }

    fn on_data_offer(&mut self, offer_id: u32) {
        self.offers.insert(offer_id, Vec::new());
    }

    fn on_offer_mime(&mut self, offer_id: u32, mime_type: String) {
        if let Some(list) = self.offers.get_mut(&offer_id) {
            list.push(mime_type);
        }
    }

    fn on_primary_selection(&mut self, offer_id: u32) {
        self.offers.remove(&offer_id);
    }

    fn on_selection(&mut self, offer_id: u32, receive: impl FnOnce(String, BorrowedFd<'_>)) {
        let mimes = self.offers.remove(&offer_id).unwrap_or_default();
        let Some(mime) = pick_preferred_mime(&mimes) else {
            return;
        };
        let Ok((rd, wr)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC) else {
            return;
        };
        // Set O_NONBLOCK on our read end only so peer apps writing large payloads to `wr`
        // keep standard blocking pipe semantics.
        if set_nonblocking(rd.as_fd()).is_err() {
            return;
        }
        receive(mime.clone(), wr.as_fd());
        drop(wr);
        if self.pending_reads.len() >= MAX_PENDING_READS {
            self.pending_reads.remove(0);
        }
        self.pending_reads.push(PendingRead {
            fd: rd,
            mime,
            buf: Vec::new(),
            last_host: self.last_host_clip.clone(),
            deadline: Instant::now() + CLIPBOARD_IO_TIMEOUT,
        });
    }

    fn on_source_send(&mut self, fd: OwnedFd) {
        let Some((_, data)) = self.our_clipboard.as_ref() else {
            return;
        };
        if set_nonblocking(fd.as_fd()).is_err() {
            return;
        }
        let mut offset = 0usize;
        if matches!(write_nonblocking(&fd, data, &mut offset), WriteStep::Done) {
            return;
        }
        if self.pending_writes.len() >= MAX_PENDING_WRITES {
            self.pending_writes.remove(0);
        }
        self.pending_writes.push(PendingWrite {
            fd,
            data: data.clone(),
            offset,
            deadline: Instant::now() + CLIPBOARD_IO_TIMEOUT,
        });
    }

    fn expire_stale(&mut self, now: Instant) {
        self.pending_reads.retain(|r| r.deadline > now);
        self.pending_writes.retain(|w| w.deadline > now);
    }

    pub fn poll_with_clipboard(
        &mut self,
        wl_fd: BorrowedFd<'_>,
        host_rx: &WakeReceiver<HostEvent>,
        host_tx: &mpsc::UnboundedSender<GuestMessage>,
    ) -> Result<bool, Errno> {
        let now = Instant::now();
        self.expire_stale(now);
        if self.pending_reads.is_empty() && self.pending_writes.is_empty() {
            return Ok(poll_fd_with_wake(wl_fd, host_rx)?.primary);
        }

        let next_deadline = self
            .pending_reads
            .iter()
            .map(|r| r.deadline)
            .chain(self.pending_writes.iter().map(|w| w.deadline))
            .min()
            .unwrap_or(now);
        let wait = next_deadline.saturating_duration_since(now);
        let timeout = Timespec {
            tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(wait.subsec_nanos()),
        };

        let read_count = self.pending_reads.len();
        let (wl_ready, ready_reads, ready_writes) = {
            let wake_fd = host_rx.wake_fd();
            let mut pfds = Vec::with_capacity(2 + read_count + self.pending_writes.len());
            pfds.push(PollFd::new(&wl_fd, PollFlags::IN));
            pfds.push(PollFd::new(&wake_fd, PollFlags::IN));
            for r in &self.pending_reads {
                pfds.push(PollFd::new(&r.fd, PollFlags::IN));
            }
            for w in &self.pending_writes {
                pfds.push(PollFd::new(&w.fd, PollFlags::OUT));
            }
            match poll(&mut pfds, Some(&timeout)) {
                Ok(_) => {}
                Err(Errno::INTR) => return Ok(false),
                Err(err) => return Err(err),
            }
            if pfds[1].revents().contains(PollFlags::IN) {
                host_rx.drain_wake();
            }
            let wl_ready = !pfds[0].revents().is_empty();
            let ready_reads: Vec<usize> = pfds[2..2 + read_count]
                .iter()
                .enumerate()
                .filter_map(|(i, p)| (!p.revents().is_empty()).then_some(i))
                .collect();
            let ready_writes: Vec<usize> = pfds[2 + read_count..]
                .iter()
                .enumerate()
                .filter_map(|(i, p)| (!p.revents().is_empty()).then_some(i))
                .collect();
            (wl_ready, ready_reads, ready_writes)
        };

        self.drive_reads(&ready_reads, host_tx);
        self.drive_writes(&ready_writes);
        self.expire_stale(Instant::now());
        Ok(wl_ready)
    }

    fn drive_reads(
        &mut self,
        ready_reads: &[usize],
        host_tx: &mpsc::UnboundedSender<GuestMessage>,
    ) {
        let mut done = Vec::new();
        let mut chunk = [0u8; 8192];
        for &idx in ready_reads {
            let r = &mut self.pending_reads[idx];
            loop {
                // Read up to `MAX_CLIPBOARD_BYTES + 1` bytes so payloads strictly exceeding the
                // 128 KiB cap are detected and dropped immediately without truncating UTF-8.
                let remaining = (MAX_CLIPBOARD_BYTES + 1).saturating_sub(r.buf.len());
                if remaining == 0 {
                    done.push(idx);
                    break;
                }
                let to_read = remaining.min(chunk.len());
                match rustix::io::read(&r.fd, &mut chunk[..to_read]) {
                    Ok(0) => {
                        if r.buf.len() <= MAX_CLIPBOARD_BYTES {
                            finish_read(r, host_tx);
                        }
                        done.push(idx);
                        break;
                    }
                    Ok(n) => {
                        r.buf.extend_from_slice(&chunk[..n]);
                        if r.buf.len() > MAX_CLIPBOARD_BYTES {
                            done.push(idx);
                            break;
                        }
                    }
                    Err(Errno::AGAIN) => break,
                    Err(Errno::INTR) => {}
                    Err(_) => {
                        done.push(idx);
                        break;
                    }
                }
            }
        }
        for idx in done.into_iter().rev() {
            self.pending_reads.swap_remove(idx);
        }
    }

    fn drive_writes(&mut self, ready_writes: &[usize]) {
        let mut done = Vec::new();
        for &idx in ready_writes {
            let w = &mut self.pending_writes[idx];
            if matches!(
                write_nonblocking(&w.fd, &w.data, &mut w.offset),
                WriteStep::Done
            ) {
                done.push(idx);
            }
        }
        for idx in done.into_iter().rev() {
            self.pending_writes.swap_remove(idx);
        }
    }
}

fn finish_read(r: &mut PendingRead, host_tx: &mpsc::UnboundedSender<GuestMessage>) {
    if !r.buf.is_empty() && r.buf != r.last_host {
        let mime = std::mem::take(&mut r.mime);
        let data = std::mem::take(&mut r.buf);
        let _ = host_tx.send(make_clipboard_changed(mime, data));
    }
}

fn set_nonblocking(fd: BorrowedFd<'_>) -> Result<(), Errno> {
    let flags = fcntl_getfl(fd)?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK)
}

fn write_nonblocking(fd: &OwnedFd, data: &[u8], offset: &mut usize) -> WriteStep {
    while *offset < data.len() {
        match rustix::io::write(fd, &data[*offset..]) {
            Ok(n) if n > 0 => *offset += n,
            Err(Errno::AGAIN) => return WriteStep::Pending,
            Err(Errno::INTR) => {}
            Ok(_) | Err(_) => return WriteStep::Done,
        }
    }
    WriteStep::Done
}

fn pick_preferred_mime(mimes: &[String]) -> Option<String> {
    for &wanted in TEXT_MIMES {
        if mimes.iter().any(|m| m == wanted) {
            return Some(wanted.to_owned());
        }
    }
    mimes.iter().find(|m| m.starts_with("text/")).cloned()
}

macro_rules! impl_data_control_dispatch {
    (
        manager: $mgr:ty,
        device: $dev:ty,
        device_mod: $dev_mod:ident,
        offer: $offer:ty,
        offer_mod: $offer_mod:ident,
        source: $src:ty,
        source_mod: $src_mod:ident,
        variant: $variant:ident,
    ) => {
        wayland_client::delegate_noop!(WlState: ignore $mgr);

        impl Dispatch<$dev, ()> for WlState {
            fn event(
                state: &mut Self,
                _: &$dev,
                event: $dev_mod::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $dev_mod::Event::DataOffer { id } => {
                        state.clipboard.on_data_offer(id.id().protocol_id());
                    }
                    $dev_mod::Event::Selection { id: Some(offer) } => {
                        state
                            .clipboard
                            .on_selection(offer.id().protocol_id(), |mime, fd| {
                                offer.receive(mime, fd);
                            });
                        offer.destroy();
                    }
                    $dev_mod::Event::PrimarySelection { id: Some(offer) } => {
                        state
                            .clipboard
                            .on_primary_selection(offer.id().protocol_id());
                        offer.destroy();
                    }
                    _ => {}
                }
            }

            wayland_client::event_created_child!(WlState, $dev, [
                $dev_mod::EVT_DATA_OFFER_OPCODE => ($offer, ()),
            ]);
        }

        impl Dispatch<$offer, ()> for WlState {
            fn event(
                state: &mut Self,
                offer: &$offer,
                event: $offer_mod::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let $offer_mod::Event::Offer { mime_type } = event {
                    state
                        .clipboard
                        .on_offer_mime(offer.id().protocol_id(), mime_type);
                }
            }
        }

        impl Dispatch<$src, ()> for WlState {
            fn event(
                state: &mut Self,
                src: &$src,
                event: $src_mod::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $src_mod::Event::Send { fd, .. } => {
                        state.clipboard.on_source_send(fd);
                    }
                    $src_mod::Event::Cancelled => {
                        src.destroy();
                        if let ActiveControl::$variant { src: active, .. } =
                            &mut state.clipboard.active
                            && active.as_ref().is_some_and(|s| s == src)
                        {
                            *active = None;
                        }
                    }
                    _ => {}
                }
            }
        }
    };
}

impl_data_control_dispatch!(
    manager: ExtDataControlManagerV1,
    device: ExtDataControlDeviceV1,
    device_mod: ext_data_control_device_v1,
    offer: ExtDataControlOfferV1,
    offer_mod: ext_data_control_offer_v1,
    source: ExtDataControlSourceV1,
    source_mod: ext_data_control_source_v1,
    variant: Ext,
);

impl_data_control_dispatch!(
    manager: ZwlrDataControlManagerV1,
    device: ZwlrDataControlDeviceV1,
    device_mod: zwlr_data_control_device_v1,
    offer: ZwlrDataControlOfferV1,
    offer_mod: zwlr_data_control_offer_v1,
    source: ZwlrDataControlSourceV1,
    source_mod: zwlr_data_control_source_v1,
    variant: Wlr,
);

#[cfg(test)]
mod tests {
    use super::*;

    fn pump_pipe_read(payload: Vec<u8>) -> Option<ClipboardPayload> {
        let (rd, wr) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).expect("pipe");
        set_nonblocking(rd.as_fd()).expect("nonblock");
        let writer = std::thread::spawn(move || {
            let mut off = 0usize;
            while off < payload.len() {
                match rustix::io::write(&wr, &payload[off..]) {
                    Ok(n) if n > 0 => off += n,
                    Err(Errno::INTR) => {}
                    Ok(_) | Err(_) => break,
                }
            }
        });

        let mut state = ClipboardState::new();
        state.pending_reads.push(PendingRead {
            fd: rd,
            mime: "text/plain;charset=utf-8".to_owned(),
            buf: Vec::new(),
            last_host: Vec::new(),
            deadline: Instant::now() + CLIPBOARD_IO_TIMEOUT,
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        while !state.pending_reads.is_empty() {
            state.drive_reads(&[0], &tx);
            if !state.pending_reads.is_empty() {
                std::thread::yield_now();
            }
        }
        writer.join().expect("writer thread");
        match rx.try_recv().ok()? {
            GuestMessage::ClipboardChanged(cb) => Some(cb),
            _ => None,
        }
    }

    #[test]
    fn clipboard_pipe_accepts_exact_128_kib_and_drops_oversized() {
        let exact = vec![b'a'; MAX_CLIPBOARD_BYTES];
        let delivered = pump_pipe_read(exact.clone()).expect("128 KiB payload should pass");
        assert_eq!(delivered.mime_type, "text/plain;charset=utf-8");
        assert_eq!(delivered.data.len(), MAX_CLIPBOARD_BYTES);
        assert_eq!(delivered.data, exact);

        let oversized = vec![b'b'; MAX_CLIPBOARD_BYTES + 1];
        assert!(
            pump_pipe_read(oversized).is_none(),
            "payload exceeding 128 KiB must be dropped"
        );
    }
}
