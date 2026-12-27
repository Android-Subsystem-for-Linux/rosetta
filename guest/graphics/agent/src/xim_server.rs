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
use anyhow::{Context, Result};
#[cfg(target_os = "linux")]
use tokio::sync::mpsc;
#[cfg(target_os = "linux")]
use x11rb::connection::Connection;
#[cfg(target_os = "linux")]
use x11rb::protocol::xproto::{
    ConnectionExt as _, EventMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask, KeyPressEvent,
    Window,
};
#[cfg(target_os = "linux")]
use x11rb::rust_connection::{DefaultStream, RustConnection};
#[cfg(target_os = "linux")]
use xim::x11rb::X11rbServer;
#[cfg(target_os = "linux")]
use xim::{
    InputContext, InputStyle, Server, ServerError, ServerHandler, UserInputContext, XimConnections,
};

#[cfg(target_os = "linux")]
use crate::proto::{
    CommittedHistory, CursorRect, GuestMessage, HostEvent, ImeUpdate, WakeReceiver, make_ime_state,
    poll_fd_with_wake,
};

const FAMILY_LOCAL: u16 = 256;
const FAMILY_LOCAL_HOST: u16 = 252;
const FAMILY_WILD: u16 = 65535;
const MIT_MAGIC_COOKIE_1: &[u8] = b"MIT-MAGIC-COOKIE-1";

/// Parses a local X11 display string (`":0"`, `":1.0"`, `"unix:0"`, `"unix/:0"`) into
/// `(display_num, screen)` via `x11rb_protocol::parse_display`. Rejects remote TCP displays.
#[cfg(target_os = "linux")]
pub(crate) fn parse_local_display(display: &str) -> Option<(u16, usize)> {
    // `x11rb_protocol` treats `unix:<path>` as a launchd direct socket path rather than a display
    // number; rewrite `unix:<n>` to `:<n>` while leaving `unix/<path>` and `unix/:<n>` intact.
    let candidate = match display.strip_prefix("unix:") {
        Some(rest) if !rest.starts_with('/') => format!(":{rest}"),
        _ => display.to_owned(),
    };
    let parsed =
        x11rb::reexports::x11rb_protocol::parse_display::parse_display_with_file_exists_callback(
            &candidate,
            |_| false,
        )
        .ok()?;
    if !parsed.host.is_empty() || !matches!(parsed.protocol.as_deref(), None | Some("unix")) {
        return None;
    }
    Some((parsed.display, usize::from(parsed.screen)))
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

fn push_unique_cookie(out: &mut Vec<(Vec<u8>, Vec<u8>)>, cookie: (Vec<u8>, Vec<u8>)) {
    if !out.contains(&cookie) {
        out.push(cookie);
    }
}

/// Extracts all local `MIT-MAGIC-COOKIE-1` `(name, data)` pairs for `display_num` from raw
/// Xauthority bytes, ordering exact display-number matches before wildcard matches.
pub(crate) fn parse_xauth_cookies(bytes: &[u8], display_num: u16) -> Vec<(Vec<u8>, Vec<u8>)> {
    let display_str = display_num.to_string();
    let display_bytes = display_str.as_bytes();
    let mut off = 0usize;
    let mut exact = Vec::new();
    let mut wildcards = Vec::new();

    while off < bytes.len() {
        let Some(family) = read_be_u16(bytes, &mut off) else {
            break;
        };
        let Some(_address) = read_xauth_bytes(bytes, &mut off) else {
            break;
        };
        let Some(number) = read_xauth_bytes(bytes, &mut off) else {
            break;
        };
        let Some(name) = read_xauth_bytes(bytes, &mut off) else {
            break;
        };
        let Some(data) = read_xauth_bytes(bytes, &mut off) else {
            break;
        };

        if !matches!(family, FAMILY_LOCAL | FAMILY_LOCAL_HOST | FAMILY_WILD) {
            continue;
        }
        if name != MIT_MAGIC_COOKIE_1 || data.is_empty() {
            continue;
        }
        let pair = (name.to_vec(), data.to_vec());
        if number == display_bytes {
            push_unique_cookie(&mut exact, pair);
        } else if number.is_empty() {
            push_unique_cookie(&mut wildcards, pair);
        }
    }
    for cookie in wildcards {
        push_unique_cookie(&mut exact, cookie);
    }
    exact
}

/// Discovers all candidate Xauthority cookies for `display_num`, ordered from explicit
/// `xauthority` first and then newest-to-oldest KWin-style `xauth_*` files inside `runtime_dir`.
pub(crate) fn find_xauth_cookies_for_display(
    display_num: u16,
    xauthority: Option<&Path>,
    runtime_dir: Option<&Path>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut cookies = Vec::new();
    if let Some(path) = xauthority
        && let Ok(bytes) = fs::read(path)
    {
        for cookie in parse_xauth_cookies(&bytes, display_num) {
            push_unique_cookie(&mut cookies, cookie);
        }
    }

    let Some(dir) = runtime_dir else {
        return cookies;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return cookies;
    };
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
        if let Ok(bytes) = fs::read(&path) {
            for cookie in parse_xauth_cookies(&bytes, display_num) {
                push_unique_cookie(&mut cookies, cookie);
            }
        }
    }
    cookies
}

#[cfg(target_os = "linux")]
pub fn run_xim_loop(
    host_tx: &mpsc::UnboundedSender<GuestMessage>,
    mut host_rx: WakeReceiver<HostEvent>,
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
                eprintln!("asl-guest-agent: XIM server on {display} exited: {err:#}");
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
const XIM_DEFAULT_LINE_HEIGHT_PX: i32 = 24;
#[cfg(target_os = "linux")]
// XIM `XNSpotLocation` specifies the text baseline; add a small descender margin so glyph
// descenders and terminal block cursors stay fully clear of the host keyboard bar.
const XIM_BASELINE_DESCENT_PX: i32 = 8;

#[cfg(target_os = "linux")]
const XK_BACKSPACE: u32 = 0xFF08;
#[cfg(target_os = "linux")]
const DEFAULT_X11_BACKSPACE_KEYCODE: u8 = 22;

#[cfg(target_os = "linux")]
fn lookup_backspace_keycode(conn: &RustConnection) -> u8 {
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    let count = max_kc.saturating_sub(min_kc).saturating_add(1);
    if count == 0 {
        return DEFAULT_X11_BACKSPACE_KEYCODE;
    }
    let Ok(cookie) = conn.get_keyboard_mapping(min_kc, count) else {
        return DEFAULT_X11_BACKSPACE_KEYCODE;
    };
    let Ok(reply) = cookie.reply() else {
        return DEFAULT_X11_BACKSPACE_KEYCODE;
    };
    let stride = usize::from(reply.keysyms_per_keycode);
    if stride == 0 {
        return DEFAULT_X11_BACKSPACE_KEYCODE;
    }
    for (idx, chunk) in reply.keysyms.chunks_exact(stride).enumerate() {
        if chunk.contains(&XK_BACKSPACE)
            && let Ok(offset) = u8::try_from(idx)
            && let Some(kc) = min_kc.checked_add(offset)
        {
            return kc;
        }
    }
    DEFAULT_X11_BACKSPACE_KEYCODE
}

#[cfg(target_os = "linux")]
struct XimHandler<'a> {
    conn: &'a RustConnection,
    root_win: Window,
    backspace_keycode: u8,
    host_tx: mpsc::UnboundedSender<GuestMessage>,
    xim_focused: &'a AtomicBool,
    focused_ic: Option<InputContext>,
    reported_cursor: Option<Option<(u16, u16, u16, u16)>>,
    history: CommittedHistory,
    debug: bool,
}

#[cfg(target_os = "linux")]
impl<'a> XimHandler<'a> {
    fn new(
        conn: &'a RustConnection,
        root_win: Window,
        host_tx: mpsc::UnboundedSender<GuestMessage>,
        xim_focused: &'a AtomicBool,
    ) -> Self {
        Self {
            conn,
            root_win,
            backspace_keycode: lookup_backspace_keycode(conn),
            host_tx,
            xim_focused,
            focused_ic: None,
            reported_cursor: None,
            history: CommittedHistory::default(),
            debug: std::env::var_os("ASL_AGENT_DEBUG").is_some(),
        }
    }

    fn resolve_spot_cursor(&self, ic: &InputContext) -> Option<CursorRect> {
        let spot = ic.preedit_spot();
        if spot.x == 0 && spot.y == 0 {
            return None;
        }
        let tr = self
            .conn
            .translate_coordinates(ic.client_win(), self.root_win, spot.x, spot.y)
            .ok()?
            .reply()
            .ok()?;
        let geom = self.conn.get_geometry(self.root_win).ok()?.reply().ok()?;
        let root_w = i32::from(geom.width);
        let root_h = i32::from(geom.height);
        let dst_x = i32::from(tr.dst_x);
        let dst_y = i32::from(tr.dst_y);
        if self.debug {
            eprintln!(
                "asl-guest-agent: xim spot=({},{}) root=({dst_x},{dst_y}) screen=({root_w},{root_h})",
                spot.x, spot.y
            );
        }
        if root_w <= 0 || root_h <= 0 {
            return None;
        }
        let bottom = (dst_y + XIM_BASELINE_DESCENT_PX).clamp(0, root_h);
        let top = (bottom - XIM_DEFAULT_LINE_HEIGHT_PX).max(0);
        let h = (bottom - top).max(XIM_DEFAULT_LINE_HEIGHT_PX.min(root_h - top));
        CursorRect::from_display_coords(dst_x.clamp(0, root_w - 1), top, 2, h, root_w, root_h)
    }

    fn emit_focused_state(&mut self, ic: &InputContext, force: bool) {
        let cursor = self.resolve_spot_cursor(ic);
        let q = cursor.map(CursorRect::quantize);
        if !force && self.reported_cursor == Some(q) {
            return;
        }
        self.reported_cursor = Some(q);
        let _ = self.host_tx.send(make_ime_state(true, cursor, 0, 0));
    }

    fn clear_focus(&mut self) {
        self.focused_ic = None;
        self.reported_cursor = None;
        self.history.clear();
        self.xim_focused.store(false, Ordering::Release);
        let _ = self.host_tx.send(make_ime_state(false, None, 0, 0));
    }

    fn send_backspaces(&self, client_win: Window, count: usize) {
        let press = KeyPressEvent {
            response_type: KEY_PRESS_EVENT,
            detail: self.backspace_keycode,
            sequence: 0,
            time: x11rb::CURRENT_TIME,
            root: self.root_win,
            event: client_win,
            child: x11rb::NONE,
            root_x: 0,
            root_y: 0,
            event_x: 0,
            event_y: 0,
            state: KeyButMask::default(),
            same_screen: true,
        };
        let release = KeyPressEvent {
            response_type: KEY_RELEASE_EVENT,
            ..press
        };
        for _ in 0..count {
            let _ = self
                .conn
                .send_event(false, client_win, EventMask::KEY_PRESS, press);
            let _ = self
                .conn
                .send_event(false, client_win, EventMask::KEY_RELEASE, release);
        }
    }

    fn apply_ime_update<S: Server>(&mut self, server: &mut S, upd: &ImeUpdate) {
        let Some(ic) = self.focused_ic.as_mut() else {
            return;
        };
        let client_win = ic.client_win();
        if !upd.preedit_text.is_empty() {
            let _ = server.preedit_draw(ic, &upd.preedit_text);
        } else if upd.clear_preedit {
            let _ = server.preedit_draw(ic, "");
        }
        if upd.delete_before_utf16 > 0 {
            let backspaces = self
                .history
                .delete_utf16_to_backspaces(upd.delete_before_utf16, 64);
            self.send_backspaces(client_win, backspaces);
        }
        if !upd.commit_text.is_empty() {
            if let Some(ic) = self.focused_ic.as_mut() {
                let _ = server.commit(ic, &upd.commit_text);
            }
            self.history.record_commit(&upd.commit_text);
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
            self.clear_focus();
        }
        Ok(())
    }

    fn handle_reset_ic(
        &mut self,
        _server: &mut S,
        _user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<String, ServerError> {
        self.history.clear();
        Ok(String::new())
    }

    fn handle_set_focus(
        &mut self,
        _server: &mut S,
        user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<(), ServerError> {
        self.history.clear();
        self.focused_ic = Some(InputContext::new(
            user_ic.ic.client_win(),
            user_ic.ic.input_method_id(),
            user_ic.ic.input_context_id(),
            user_ic.ic.locale().to_owned(),
        ));
        self.xim_focused.store(true, Ordering::Release);
        self.emit_focused_state(&user_ic.ic, true);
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
            self.clear_focus();
        }
        Ok(())
    }

    fn handle_set_ic_values(
        &mut self,
        _server: &mut S,
        user_ic: &mut UserInputContext<Self::InputContextData>,
    ) -> Result<(), ServerError> {
        if self.focused_ic.as_ref().is_some_and(|ic| {
            ic.client_win() == user_ic.ic.client_win()
                && ic.input_context_id() == user_ic.ic.input_context_id()
        }) {
            self.emit_focused_state(&user_ic.ic, false);
        }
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
fn connect_x11(display: &str) -> Result<(RustConnection, usize)> {
    if let Some((disp_num, screen)) = parse_local_display(display) {
        let xauth_env = std::env::var_os("XAUTHORITY").map(PathBuf::from);
        let runtime_env = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let cookies =
            find_xauth_cookies_for_display(disp_num, xauth_env.as_deref(), runtime_env.as_deref());
        let sock_path = format!("/tmp/.X11-unix/X{disp_num}");
        for (auth_name, auth_data) in cookies {
            let Ok(unix) = UnixStream::connect(&sock_path) else {
                break;
            };
            let Ok((stream, _)) = DefaultStream::from_unix_stream(unix) else {
                continue;
            };
            if let Ok(conn) = RustConnection::connect_to_stream_with_auth_info(
                stream, screen, auth_name, auth_data,
            ) {
                return Ok((conn, screen));
            }
        }
    }
    RustConnection::connect(Some(display)).context("X11 connect")
}

#[cfg(target_os = "linux")]
fn serve_x11_display(
    display: &str,
    host_tx: &mpsc::UnboundedSender<GuestMessage>,
    host_rx: &mut WakeReceiver<HostEvent>,
    xim_focused: &AtomicBool,
) -> Result<()> {
    let (conn, screen_num) = connect_x11(display)?;
    let root_win = conn.setup().roots[screen_num].root;
    let mut server = X11rbServer::init(&conn, screen_num, "asl", xim::ALL_LOCALES)
        .context("X11rbServer::init")?;
    let mut connections = XimConnections::new();
    let mut handler = XimHandler::new(&conn, root_win, host_tx.clone(), xim_focused);

    loop {
        loop {
            match host_rx.try_recv() {
                Ok(HostEvent::ImeUpdate(upd)) => {
                    handler.apply_ime_update(&mut server, &upd);
                    let _ = conn.flush();
                }
                Ok(
                    HostEvent::ClipboardSet(_)
                    | HostEvent::DisplayConfig(_)
                    | HostEvent::ImeOcclusion(_)
                    | HostEvent::SafeArea(_),
                ) => {}
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        while let Some(ev) = conn.poll_for_event().context("X11 poll_for_event")? {
            server
                .filter_event(&ev, &mut connections, &mut handler)
                .context("XIM filter_event")?;
        }
        let _ = conn.flush();
        poll_fd_with_wake(conn.stream().as_fd(), host_rx).context("X11 poll")?;
    }
}

#[cfg(test)]
#[path = "xim_server_tests.rs"]
mod tests;
