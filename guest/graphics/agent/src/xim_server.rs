//! Pure-Rust XIM server (`XMODIFIERS=@im=asl`) using `xim` + `x11rb` so Xwayland applications
//! running under Phosh or Plasma Mobile receive Android native IME preedit and CJK/Emoji commits
//! without interfering with regular hardware/evdev keyboard events.

use std::os::fd::AsFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::KeyPressEvent;
use x11rb::rust_connection::RustConnection;
use xim::x11rb::X11rbServer;
use xim::{
    InputContext, InputStyle, Server, ServerError, ServerHandler, UserInputContext, XimConnections,
};

use crate::proto::{WakeReceiver, make_ime_state, pb};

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

struct XimHandler<'a> {
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    xim_focused: &'a AtomicBool,
    focused_ic: Option<InputContext>,
}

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

fn serve_x11_display(
    display: &str,
    host_tx: &mpsc::UnboundedSender<pb::GuestToHost>,
    host_rx: &mut WakeReceiver<pb::host_to_guest::Payload>,
    xim_focused: &AtomicBool,
) -> Result<(), String> {
    let (conn, screen_num) =
        RustConnection::connect(Some(display)).map_err(|e| format!("X11 connect: {e}"))?;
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
