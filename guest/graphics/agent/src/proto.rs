//! Protobuf transport to host `AgentBridge` (`/mnt/asl/run/display/agent`) and UTF-16 ↔ UTF-8/UTF-32
//! surrounding-text deletion converters shared by Wayland, KWin, IBus, and XIM bridges.

use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(target_os = "linux")]
use anyhow::{Context, Result};
use prost::Message;
use tokio::net::UnixStream;
use tokio::sync::mpsc;

pub use asl_abi_agent::{
    DEFAULT_AGENT_SOCKET, FrameReader, FrameWriter, WriteStep, encode_frame, pb,
};

pub fn decode_host_frame(bytes: &[u8]) -> Option<pb::host_to_guest::Payload> {
    pb::HostToGuest::decode(bytes).ok()?.payload
}

/// Normalized text-input cursor bounding box in display space (`[0.0, 1.0]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl CursorRect {
    /// Normalizes a compositor-space rectangle `(x, y, w, h)` against the active display space
    /// `(space_w, space_h)`. Rejects non-positive display dimensions or coordinates outside the
    /// screen bounds (e.g. unclamped negative relative popup offsets).
    pub fn from_display_coords(
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        space_w: i32,
        space_h: i32,
    ) -> Option<Self> {
        if space_w <= 0 || space_h <= 0 {
            return None;
        }
        if x < 0 || y < 0 || x >= space_w || y >= space_h {
            return None;
        }
        let sw = space_w as f32;
        let sh = space_h as f32;
        let nx = (x as f32 / sw).clamp(0.0, 1.0);
        let ny = (y as f32 / sh).clamp(0.0, 1.0);
        let nw = (w.max(0) as f32 / sw).clamp(0.0, 1.0 - nx);
        let nh = (h.max(0) as f32 / sh).clamp(0.0, 1.0 - ny);
        Some(Self {
            x: nx,
            y: ny,
            w: nw,
            h: nh,
        })
    }

    /// Quantized key (1/10_000 display units) used to deduplicate noisy cursor updates without
    /// relying on exact float bit equality.
    pub fn quantize(self) -> (u16, u16, u16, u16) {
        let q = |v: f32| (v.clamp(0.0, 1.0) * 10_000.0).round() as u16;
        (q(self.x), q(self.y), q(self.w), q(self.h))
    }
}

/// Deduplication key for outgoing `ImeState` messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportedImeKey {
    pub active: bool,
    pub cursor: Option<(u16, u16, u16, u16)>,
    pub content_purpose: u32,
    pub content_hint: u32,
}

impl ReportedImeKey {
    pub fn new(
        active: bool,
        cursor: Option<CursorRect>,
        content_purpose: u32,
        content_hint: u32,
    ) -> Self {
        Self {
            active,
            cursor: cursor.filter(|_| active).map(CursorRect::quantize),
            content_purpose,
            content_hint,
        }
    }
}

pub fn make_ime_state(
    active: bool,
    cursor: Option<CursorRect>,
    content_purpose: u32,
    content_hint: u32,
) -> pb::GuestToHost {
    let (has_cursor_rect, cursor_x, cursor_y, cursor_w, cursor_h) = match cursor {
        Some(c) if active => (true, c.x, c.y, c.w, c.h),
        _ => (false, 0.0, 0.0, 0.0, 0.0),
    };
    pb::GuestToHost {
        payload: Some(pb::guest_to_host::Payload::ImeState(pb::ImeState {
            active,
            cursor_x,
            cursor_y,
            cursor_w,
            cursor_h,
            content_purpose,
            content_hint,
            has_cursor_rect,
        })),
    }
}

pub fn make_clipboard_changed(mime_type: String, data: Vec<u8>) -> pb::GuestToHost {
    pb::GuestToHost {
        payload: Some(pb::guest_to_host::Payload::ClipboardChanged(
            pb::ClipboardPayload { mime_type, data },
        )),
    }
}

pub fn make_manual_ime_toggle(show: bool) -> pb::GuestToHost {
    pb::GuestToHost {
        payload: Some(pb::guest_to_host::Payload::ManualImeToggle(
            pb::ManualImeToggle { show },
        )),
    }
}

pub fn make_ime_insets_state(reserved: bool) -> pb::GuestToHost {
    pb::GuestToHost {
        payload: Some(pb::guest_to_host::Payload::ImeInsetsState(
            pb::ImeInsetsState { reserved },
        )),
    }
}

pub fn make_output_manager_state(active: bool) -> pb::GuestToHost {
    pb::GuestToHost {
        payload: Some(pb::guest_to_host::Payload::OutputManagerState(
            pb::OutputManagerState { active },
        )),
    }
}

/// Converts Android `InputConnection.deleteSurroundingText(before_utf16, after_utf16)` lengths
/// relative to `cursor_byte` inside a UTF-8 `surrounding` string into UTF-8 byte counts
/// `(before_bytes, after_bytes)` for Wayland `delete_surrounding_text`.
pub fn utf16_delete_to_utf8_bytes(
    surrounding: &str,
    cursor_byte: usize,
    del_before_u16: u32,
    del_after_u16: u32,
) -> (u32, u32) {
    let cursor = clamp_char_boundary(surrounding, cursor_byte);
    let before_str = &surrounding[..cursor];
    let after_str = &surrounding[cursor..];

    let before_bytes = if del_before_u16 == 0 {
        0
    } else if before_str.is_empty() {
        // Compositor has not delivered surrounding text yet; best-effort ASCII/BMP byte count.
        del_before_u16
    } else {
        let mut rem = del_before_u16 as usize;
        let mut bytes = 0usize;
        for ch in before_str.chars().rev() {
            let u16_len = ch.len_utf16();
            if rem == 0 {
                break;
            }
            bytes += ch.len_utf8();
            rem = rem.saturating_sub(u16_len);
        }
        bytes as u32
    };

    let after_bytes = if del_after_u16 == 0 {
        0
    } else if after_str.is_empty() {
        del_after_u16
    } else {
        let mut rem = del_after_u16 as usize;
        let mut bytes = 0usize;
        for ch in after_str.chars() {
            let u16_len = ch.len_utf16();
            if rem == 0 {
                break;
            }
            bytes += ch.len_utf8();
            rem = rem.saturating_sub(u16_len);
        }
        bytes as u32
    };

    (before_bytes, after_bytes)
}

/// Converts Android UTF-16 `deleteSurroundingText` counts into IBus `DeleteSurroundingText(offset, nchars)`
/// Unicode scalar counts relative to `cursor_byte` inside `surrounding`.
pub fn utf16_delete_to_chars(
    surrounding: &str,
    cursor_byte: usize,
    del_before_u16: u32,
    del_after_u16: u32,
) -> (i32, u32) {
    let cursor = clamp_char_boundary(surrounding, cursor_byte);
    let before_str = &surrounding[..cursor];
    let after_str = &surrounding[cursor..];

    let before_chars = if del_before_u16 == 0 {
        0u32
    } else if before_str.is_empty() {
        del_before_u16
    } else {
        let mut rem = del_before_u16 as usize;
        let mut count = 0u32;
        for ch in before_str.chars().rev() {
            if rem == 0 {
                break;
            }
            count += 1;
            rem = rem.saturating_sub(ch.len_utf16());
        }
        count
    };

    let after_chars = if del_after_u16 == 0 {
        0u32
    } else if after_str.is_empty() {
        del_after_u16
    } else {
        let mut rem = del_after_u16 as usize;
        let mut count = 0u32;
        for ch in after_str.chars() {
            if rem == 0 {
                break;
            }
            count += 1;
            rem = rem.saturating_sub(ch.len_utf16());
        }
        count
    };

    let offset = -(before_chars as i32);
    let total = before_chars.saturating_add(after_chars);
    (offset, total)
}

fn clamp_char_boundary(s: &str, mut byte_idx: usize) -> usize {
    if byte_idx >= s.len() {
        return s.len();
    }
    while byte_idx > 0 && !s.is_char_boundary(byte_idx) {
        byte_idx -= 1;
    }
    byte_idx
}

/// Persistent auto-reconnecting Unix stream link to host `AgentBridge`.
pub struct HostClient {
    pub tx: mpsc::UnboundedSender<pb::GuestToHost>,
    pub rx: mpsc::UnboundedReceiver<pb::host_to_guest::Payload>,
}

pub fn spawn_host_client(socket_path: impl AsRef<Path>) -> HostClient {
    let path: PathBuf = socket_path.as_ref().to_path_buf();
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let (in_tx, in_rx) = mpsc::unbounded_channel();
    tokio::spawn(run_host_client_loop(path, out_rx, in_tx));
    HostClient {
        tx: out_tx,
        rx: in_rx,
    }
}

/// Unbounded channel paired with a Linux `eventfd` so blocking `poll()` loops sleep indefinitely
/// at 0% idle wakeup and wake immediately with zero latency when a message or disconnect arrives.
#[cfg(target_os = "linux")]
pub struct WakeSender<T> {
    tx: mpsc::UnboundedSender<T>,
    wake_fd: std::sync::Arc<std::os::fd::OwnedFd>,
}

#[cfg(target_os = "linux")]
impl<T> WakeSender<T> {
    pub fn send(&self, msg: T) -> bool {
        let ok = self.tx.send(msg).is_ok();
        let _ = rustix::io::write(&*self.wake_fd, &1u64.to_ne_bytes());
        ok
    }
}

#[cfg(target_os = "linux")]
impl<T> Drop for WakeSender<T> {
    fn drop(&mut self) {
        let _ = rustix::io::write(&*self.wake_fd, &1u64.to_ne_bytes());
    }
}

#[cfg(target_os = "linux")]
pub struct WakeReceiver<T> {
    rx: mpsc::UnboundedReceiver<T>,
    wake_fd: std::sync::Arc<std::os::fd::OwnedFd>,
}

#[cfg(target_os = "linux")]
impl<T> WakeReceiver<T> {
    pub fn wake_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.wake_fd.as_fd()
    }

    pub fn drain_wake(&self) {
        let mut buf = [0u8; 8];
        while rustix::io::read(&*self.wake_fd, &mut buf).is_ok() {}
    }

    pub fn try_recv(&mut self) -> Result<T, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }
}

#[cfg(target_os = "linux")]
pub fn wake_channel<T>() -> Result<(WakeSender<T>, WakeReceiver<T>)> {
    let fd = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .context("create wake eventfd")?;
    let wake_fd = std::sync::Arc::new(fd);
    let (tx, rx) = mpsc::unbounded_channel();
    Ok((
        WakeSender {
            tx,
            wake_fd: std::sync::Arc::clone(&wake_fd),
        },
        WakeReceiver { rx, wake_fd },
    ))
}

#[cfg(target_os = "linux")]
pub struct PollReady {
    pub primary: bool,
}

/// Blocks until either `primary_fd` has events or `host_rx`'s wake eventfd is signaled.
/// Drains the wake eventfd automatically when triggered; returns `primary = false` on `EINTR`.
#[cfg(target_os = "linux")]
pub fn poll_fd_with_wake<T>(
    primary_fd: std::os::fd::BorrowedFd<'_>,
    host_rx: &WakeReceiver<T>,
) -> Result<PollReady, rustix::io::Errno> {
    let wake_fd = host_rx.wake_fd();
    let mut pfds = [
        rustix::event::PollFd::new(&primary_fd, rustix::event::PollFlags::IN),
        rustix::event::PollFd::new(&wake_fd, rustix::event::PollFlags::IN),
    ];
    match rustix::event::poll(&mut pfds, None) {
        Ok(_) => {
            if pfds[1].revents().contains(rustix::event::PollFlags::IN) {
                host_rx.drain_wake();
            }
            Ok(PollReady {
                primary: !pfds[0].revents().is_empty(),
            })
        }
        Err(rustix::io::Errno::INTR) => Ok(PollReady { primary: false }),
        Err(err) => Err(err),
    }
}

pub(crate) async fn run_host_client_loop(
    path: PathBuf,
    mut out_rx: mpsc::UnboundedReceiver<pb::GuestToHost>,
    in_tx: mpsc::UnboundedSender<pb::host_to_guest::Payload>,
) {
    loop {
        match UnixStream::connect(&path).await {
            Ok(stream) => {
                if !pump_connection(stream, &mut out_rx, &in_tx).await {
                    return;
                }
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

async fn pump_connection(
    stream: UnixStream,
    out_rx: &mut mpsc::UnboundedReceiver<pb::GuestToHost>,
    in_tx: &mpsc::UnboundedSender<pb::host_to_guest::Payload>,
) -> bool {
    let mut writer: FrameWriter<()> = FrameWriter::new();
    let mut reader = FrameReader::new();

    loop {
        let want_write = writer.is_busy();
        tokio::select! {
            biased;
            next = out_rx.recv(), if !want_write => {
                match next {
                    Some(msg) => writer.enqueue(encode_frame(&msg), ()),
                    None => return false,
                }
            }
            w = stream.writable(), if want_write => {
                if w.is_err() || matches!(writer.try_write(&stream), WriteStep::Closed) {
                    return true;
                }
            }
            r = stream.readable() => {
                if r.is_err() {
                    return true;
                }
                let ok = reader.pump_reads(&stream, "agent host link", |frame| {
                    if let Some(payload) = decode_host_frame(frame) {
                        let _ = in_tx.send(payload);
                    }
                });
                if !ok {
                    return true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_delete_converts_cjk_and_surrogate_emoji_to_utf8_bytes() {
        // "你" (3B UTF-8, 1 UTF-16), "🚀" (4B UTF-8, 2 UTF-16), "a" (1B, 1 UTF-16)
        let s = "你🚀a好";
        // Cursor right after "你🚀" (byte 7): delete 2 UTF-16 units before ("🚀" = 4B) and 1 after ("a" = 1B).
        assert_eq!(utf16_delete_to_utf8_bytes(s, 7, 2, 1), (4, 1));
        // Delete 3 UTF-16 units before ("你🚀" = 7B) and 2 after ("a好" = 4B).
        assert_eq!(utf16_delete_to_utf8_bytes(s, 7, 3, 2), (7, 4));
        // IBus scalar char counts: "🚀" is 1 char, "你🚀" is 2 chars, "a好" is 2 chars.
        assert_eq!(utf16_delete_to_chars(s, 7, 2, 1), (-1, 2));
        assert_eq!(utf16_delete_to_chars(s, 7, 3, 2), (-2, 4));
    }

    #[test]
    fn frame_roundtrip_encodes_length_prefix_and_payload() {
        let msg = pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::ImeUpdate(pb::ImeUpdate {
                preedit_text: "nihao".into(),
                commit_text: "你好".into(),
                clear_preedit: true,
                delete_before_utf16: 2,
                delete_after_utf16: 0,
            })),
        };
        let frame = encode_frame(&msg);
        let len = u32::from_le_bytes(frame[0..4].try_into().unwrap()) as usize;
        assert_eq!(len, frame.len() - 4);
        let Some(pb::host_to_guest::Payload::ImeUpdate(decoded)) = decode_host_frame(&frame[4..])
        else {
            panic!("expected ImeUpdate");
        };
        assert_eq!(decoded.commit_text, "你好");
        assert_eq!(decoded.delete_before_utf16, 2);
    }

    #[test]
    fn cursor_rect_normalizes_valid_bounds_and_rejects_unclamped_offsets() {
        let c = CursorRect::from_display_coords(108, 1080, 4, 24, 540, 1200).expect("valid");
        assert!((c.x - 0.2).abs() < 1e-5);
        assert!((c.y - 0.9).abs() < 1e-5);
        assert!((c.h - 0.02).abs() < 1e-5);
        assert!(CursorRect::from_display_coords(10, -24, 2, 24, 540, 1200).is_none());
        assert!(CursorRect::from_display_coords(10, 1200, 2, 24, 540, 1200).is_none());
        assert!(CursorRect::from_display_coords(10, 20, 2, 24, 0, 1200).is_none());
    }
}
