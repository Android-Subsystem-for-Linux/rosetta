//! Pure-Rust XIM server (`XMODIFIERS=@im=asl`) using `xim` + `x11rb` so Xwayland applications
//! running under Phosh or Plasma Mobile receive Android native IME preedit and CJK/Emoji commits
//! without interfering with regular hardware/evdev keyboard events.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(target_os = "linux")]
use std::os::fd::AsFd;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use tokio::sync::mpsc;
#[cfg(target_os = "linux")]
use x11rb::connection::Connection;
#[cfg(target_os = "linux")]
use x11rb::protocol::xproto::KeyPressEvent;
#[cfg(target_os = "linux")]
use x11rb::rust_connection::{DefaultStream, RustConnection};
#[cfg(target_os = "linux")]
use xim::x11rb::X11rbServer;
#[cfg(target_os = "linux")]
use xim::{
    InputContext, InputStyle, Server, ServerError, ServerHandler, UserInputContext, XimConnections,
};

#[cfg(target_os = "linux")]
use crate::proto::{WakeReceiver, make_ime_state, pb};

const FAMILY_LOCAL: u16 = 256;
const FAMILY_LOCAL_HOST: u16 = 252;
const FAMILY_WILD: u16 = 65535;
const MIT_MAGIC_COOKIE_1: &[u8] = b"MIT-MAGIC-COOKIE-1";

/// Parses a local X11 display string (`":0"`, `":1.0"`, `"unix/:0"`) into `(display_num, screen)`.
pub(crate) fn parse_local_display(display: &str) -> Option<(u16, usize)> {
    let tail = display.rsplit_once(':')?.1;
    let (disp_str, screen_str) = match tail.split_once('.') {
        Some((d, s)) => (d, Some(s)),
        None => (tail, None),
    };
    let disp: u16 = disp_str.parse().ok()?;
    let screen: usize = match screen_str {
        Some(s) => s.parse().ok()?,
        None => 0,
    };
    Some((disp, screen))
}

fn read_be_u16(bytes: &[u8], off: &mut usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let slice = bytes.get(*off..end)?;
    *off = end;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_xauth_bytes<'a>(bytes: &'a [u8], off: &mut usize) -> Option<&'a [u8]> {
    let len = usize::from(read_be_u16(bytes, off)?);
    let end = off.checked_add(len)?;
    let slice = bytes.get(*off..end)?;
    *off = end;
    Some(slice)
}

/// Extracts a local `MIT-MAGIC-COOKIE-1` `(name, data)` pair for `display_num` from raw Xauthority
/// bytes. Prefers an exact display-number match and falls back to wildcard display numbers.
pub(crate) fn parse_xauth_cookie(bytes: &[u8], display_num: u16) -> Option<(Vec<u8>, Vec<u8>)> {
    let display_str = display_num.to_string();
    let display_bytes = display_str.as_bytes();
    let mut off = 0usize;
    let mut wildcard_match: Option<(Vec<u8>, Vec<u8>)> = None;

    while off < bytes.len() {
        let family = read_be_u16(bytes, &mut off)?;
        let _address = read_xauth_bytes(bytes, &mut off)?;
        let number = read_xauth_bytes(bytes, &mut off)?;
        let name = read_xauth_bytes(bytes, &mut off)?;
        let data = read_xauth_bytes(bytes, &mut off)?;

        if !matches!(family, FAMILY_LOCAL | FAMILY_LOCAL_HOST | FAMILY_WILD) {
            continue;
        }
        if name != MIT_MAGIC_COOKIE_1 || data.is_empty() {
            continue;
        }
        if number == display_bytes {
            return Some((name.to_vec(), data.to_vec()));
        }
        if number.is_empty() && wildcard_match.is_none() {
            wildcard_match = Some((name.to_vec(), data.to_vec()));
        }
    }
    wildcard_match
}

/// Discovers the newest Xauthority cookie for `display_num`, checking explicit `xauthority` first
/// and then KWin-style `xauth_*` files inside `runtime_dir` (created after `asl-guest-agent` starts).
pub(crate) fn find_xauth_cookie_for_display(
    display_num: u16,
    xauthority: Option<&Path>,
    runtime_dir: Option<&Path>,
) -> Option<(Vec<u8>, Vec<u8>)> {
    if let Some(path) = xauthority
        && let Ok(bytes) = fs::read(path)
        && let Some(cookie) = parse_xauth_cookie(&bytes, display_num)
    {
        return Some(cookie);
    }

    let dir = runtime_dir?;
    let entries = fs::read_dir(dir).ok()?;
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("xauth_") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        candidates.push((mtime, entry.path()));
    }
    // Try newest first so a restarted KWin/Xwayland session's cookie wins over stale leftovers.
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, path) in candidates {
        if let Ok(bytes) = fs::read(&path)
            && let Some(cookie) = parse_xauth_cookie(&bytes, display_num)
        {
            return Some(cookie);
        }
    }
    None
}

#[cfg(target_os = "linux")]
pub fn run_xim_loop(
    host_tx: &mpsc::UnboundedSender<pb::GuestToHost>,
    mut host_rx: WakeReceiver<pb::host_to_guest::Payload>,
    xim_focused: &AtomicBool,
) {
    loop {
        let Some(display) = find_x11_display() else {
            // Drain stale updates while waiting for Xwayland to spawn on demand.
            host_rx.drain_wake();
            loop {
                match host_rx.try_recv() {
                    Ok(_) => {}
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => return,
                }
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let res = serve_x11_display(&display, host_tx, &mut host_rx, xim_focused);
        xim_focused.store(false, Ordering::Release);
        match res {
            Ok(()) => return,
            Err(err) => {
                eprintln!("asl-guest-agent: XIM server on {display} exited: {err}");
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn find_x11_display() -> Option<String> {
    if let Ok(disp) = std::env::var("DISPLAY")
        && !disp.is_empty()
    {
        return Some(disp);
    }
    for n in 0..8 {
        if Path::new(&format!("/tmp/.X11-unix/X{n}")).exists() {
            return Some(format!(":{n}"));
        }
    }
    None
}

#[cfg(target_os = "linux")]
struct XimHandler<'a> {
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    xim_focused: &'a AtomicBool,
    focused_ic: Option<InputContext>,
}

#[cfg(target_os = "linux")]
impl<'a> XimHandler<'a> {
    fn new(host_tx: mpsc::UnboundedSender<pb::GuestToHost>, xim_focused: &'a AtomicBool) -> Self {
        Self {
            host_tx,
            xim_focused,
            focused_ic: None,
        }
    }

    fn apply_ime_update<S: Server>(&mut self, server: &mut S, upd: &pb::ImeUpdate) {
        let Some(ic) = self.focused_ic.as_mut() else {
            return;
        };
        if !upd.preedit_text.is_empty() {
            let _ = server.preedit_draw(ic, &upd.preedit_text);
        } else if upd.clear_preedit {
            let _ = server.preedit_draw(ic, "");
        }
        if !upd.commit_text.is_empty() {
            let _ = server.commit(ic, &upd.commit_text);
        }
    }
}

#[cfg(target_os = "linux")]
impl<S: Server<XEvent = KeyPressEvent>> ServerHandler<S> for XimHandler<'_> {
    type InputStyleArray = [InputStyle; 4];
    type InputContextData = ();

    fn new_ic_data(
        &mut self,
        _server: &mut S,
        _style: InputStyle,
    ) -> Result<Self::InputContextData, ServerError> {
        Ok(())
    }

    fn input_styles(&self) -> Self::InputStyleArray {
        [
            InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING,
            InputStyle::PREEDIT_NOTHING | InputStyle::STATUS_NOTHING,
            InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NOTHING,
            InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NONE,
        ]
    }

    fn filter_events(&self) -> u32 {
        // KeyPressMask = 1; forwarded events return false so regular keys pass through unmodified.
        1
    }

    fn handle_connect(&mut self, _server: &mut S) -> Result<(), ServerError> {
        Ok(())
    }

    fn handle_create_ic(
        &mut self,
        server: &mut S,
        user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<(), ServerError> {
        server.set_event_mask(&user_ic.ic, 1, 0)
    }

    fn handle_destroy_ic(
        &mut self,
        _server: &mut S,
        user_ic: UserInputContext<Self::InputContextData>,
    ) -> Result<(), ServerError> {
        if self.focused_ic.as_ref().is_some_and(|ic| {
            ic.client_win() == user_ic.ic.client_win()
                && ic.input_context_id() == user_ic.ic.input_context_id()
        }) {
            self.focused_ic = None;
            self.xim_focused.store(false, Ordering::Release);
            let _ = self.host_tx.send(make_ime_state(false, 0, 0, 0, 0, 0, 0));
        }
        Ok(())
    }

    fn handle_reset_ic(
        &mut self,
        _server: &mut S,
        _user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<String, ServerError> {
        Ok(String::new())
    }

    fn handle_set_focus(
        &mut self,
        _server: &mut S,
        user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<(), ServerError> {
        let spot = user_ic.ic.preedit_spot();
        self.focused_ic = Some(InputContext::new(
            user_ic.ic.client_win(),
            user_ic.ic.input_method_id(),
            user_ic.ic.input_context_id(),
            user_ic.ic.locale().to_owned(),
        ));
        self.xim_focused.store(true, Ordering::Release);
        let _ = self.host_tx.send(make_ime_state(
            true,
            i32::from(spot.x),
            i32::from(spot.y),
            0,
            0,
            0,
            0,
        ));
        Ok(())
    }

    fn handle_unset_focus(
        &mut self,
        _server: &mut S,
        user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<(), ServerError> {
        if self.focused_ic.as_ref().is_some_and(|ic| {
            ic.client_win() == user_ic.ic.client_win()
                && ic.input_context_id() == user_ic.ic.input_context_id()
        }) {
            self.focused_ic = None;
            self.xim_focused.store(false, Ordering::Release);
            let _ = self.host_tx.send(make_ime_state(false, 0, 0, 0, 0, 0, 0));
        }
        Ok(())
    }

    fn handle_set_ic_values(
        &mut self,
        _server: &mut S,
        _user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<(), ServerError> {
        Ok(())
    }

    fn handle_forward_event(
        &mut self,
        _server: &mut S,
        _user_ic: &mut UserInputContext<Self::InputContextData>,
        _xev: &S::XEvent,
    ) -> Result<bool, ServerError> {
        // Return false so regular hardware/evdev keys are echoed straight to the X11 client.
        Ok(false)
    }
}

#[cfg(target_os = "linux")]
fn connect_x11(display: &str) -> Result<(RustConnection, usize), String> {
    if let Some((disp_num, screen)) = parse_local_display(display) {
        let xauth_env = std::env::var_os("XAUTHORITY").map(PathBuf::from);
        let runtime_env = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        if let Some((auth_name, auth_data)) =
            find_xauth_cookie_for_display(disp_num, xauth_env.as_deref(), runtime_env.as_deref())
        {
            let sock_path = format!("/tmp/.X11-unix/X{disp_num}");
            let unix = UnixStream::connect(&sock_path)
                .map_err(|e| format!("X11 connect {sock_path}: {e}"))?;
            let (stream, _) =
                DefaultStream::from_unix_stream(unix).map_err(|e| format!("X11 stream: {e}"))?;
            let conn = RustConnection::connect_to_stream_with_auth_info(
                stream, screen, auth_name, auth_data,
            )
            .map_err(|e| format!("X11 auth connect: {e}"))?;
            return Ok((conn, screen));
        }
    }
    RustConnection::connect(Some(display)).map_err(|e| format!("X11 connect: {e}"))
}

#[cfg(target_os = "linux")]
fn serve_x11_display(
    display: &str,
    host_tx: &mpsc::UnboundedSender<pb::GuestToHost>,
    host_rx: &mut WakeReceiver<pb::host_to_guest::Payload>,
    xim_focused: &AtomicBool,
) -> Result<(), String> {
    let (conn, screen_num) = connect_x11(display)?;
    let mut server = X11rbServer::init(&conn, screen_num, "asl", xim::ALL_LOCALES)
        .map_err(|e| format!("X11rbServer::init: {e}"))?;
    let mut connections = XimConnections::new();
    let mut handler = XimHandler::new(host_tx.clone(), xim_focused);

    loop {
        loop {
            match host_rx.try_recv() {
                Ok(pb::host_to_guest::Payload::ImeUpdate(upd)) => {
                    handler.apply_ime_update(&mut server, &upd);
                    let _ = conn.flush();
                }
                Ok(
                    pb::host_to_guest::Payload::ClipboardSet(_)
                    | pb::host_to_guest::Payload::DisplayConfig(_),
                ) => {}
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        while let Some(ev) = conn
            .poll_for_event()
            .map_err(|e| format!("X11 poll_for_event: {e}"))?
        {
            server
                .filter_event(&ev, &mut connections, &mut handler)
                .map_err(|e| format!("XIM filter_event: {e}"))?;
        }
        let _ = conn.flush();

        let x11_fd = conn.stream().as_fd();
        let wake_fd = host_rx.wake_fd();
        let mut pfds = [
            rustix::event::PollFd::new(&x11_fd, rustix::event::PollFlags::IN),
            rustix::event::PollFd::new(&wake_fd, rustix::event::PollFlags::IN),
        ];
        match rustix::event::poll(&mut pfds, None) {
            Ok(_) => {
                if pfds[1].revents().contains(rustix::event::PollFlags::IN) {
                    host_rx.drain_wake();
                }
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(format!("X11 poll: {err}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn encode_xauth_entry(
        family: u16,
        addr: &[u8],
        number: &[u8],
        name: &[u8],
        data: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&family.to_be_bytes());
        for field in [addr, number, name, data] {
            out.extend_from_slice(&(field.len() as u16).to_be_bytes());
            out.extend_from_slice(field);
        }
        out
    }

    #[test]
    fn parse_local_display_handles_standard_forms() {
        assert_eq!(parse_local_display(":0"), Some((0, 0)));
        assert_eq!(parse_local_display(":1.2"), Some((1, 2)));
        assert_eq!(parse_local_display("unix/:3"), Some((3, 0)));
        assert_eq!(parse_local_display("bad"), None);
        assert_eq!(parse_local_display(":abc"), None);
    }

    #[test]
    fn parse_xauth_cookie_prefers_exact_display_over_wildcard() {
        let mut bytes =
            encode_xauth_entry(FAMILY_WILD, b"", b"", MIT_MAGIC_COOKIE_1, b"wildcookie");
        bytes.extend_from_slice(&encode_xauth_entry(
            FAMILY_LOCAL,
            b"host",
            b"0",
            MIT_MAGIC_COOKIE_1,
            b"exactcookie0",
        ));
        assert_eq!(
            parse_xauth_cookie(&bytes, 0),
            Some((MIT_MAGIC_COOKIE_1.to_vec(), b"exactcookie0".to_vec()))
        );
        assert_eq!(
            parse_xauth_cookie(&bytes, 1),
            Some((MIT_MAGIC_COOKIE_1.to_vec(), b"wildcookie".to_vec()))
        );
    }

    #[test]
    fn find_xauth_cookie_discovers_newest_kwin_file_in_runtime_dir() {
        let root = std::env::temp_dir().join(format!("asl-xim-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let older = root.join("xauth_older");
        let newer = root.join("xauth_newer");
        let ignored = root.join("wayland-0");
        fs::write(
            &older,
            encode_xauth_entry(
                FAMILY_LOCAL,
                b"host",
                b"0",
                MIT_MAGIC_COOKIE_1,
                b"old_cookie",
            ),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            &newer,
            encode_xauth_entry(FAMILY_WILD, b"", b"0", MIT_MAGIC_COOKIE_1, b"new_cookie"),
        )
        .unwrap();
        fs::write(&ignored, b"not xauth").unwrap();

        let found = find_xauth_cookie_for_display(0, None, Some(&root));
        assert_eq!(
            found,
            Some((MIT_MAGIC_COOKIE_1.to_vec(), b"new_cookie".to_vec()))
        );

        let explicit = root.join("explicit.xauth");
        fs::write(
            &explicit,
            encode_xauth_entry(FAMILY_LOCAL, b"host", b"0", MIT_MAGIC_COOKIE_1, b"explicit"),
        )
        .unwrap();
        assert_eq!(
            find_xauth_cookie_for_display(0, Some(&explicit), Some(&root)),
            Some((MIT_MAGIC_COOKIE_1.to_vec(), b"explicit".to_vec()))
        );

        let _ = fs::remove_dir_all(&root);
    }
}
