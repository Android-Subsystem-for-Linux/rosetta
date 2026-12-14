//! KWin Wayland virtual keyboard backend (`--kwin-im`, launched via `asl-ime.desktop` with
//! KWin's private `WAYLAND_SOCKET` FD) speaking `zwp_input_method_v1` and relaying IME focus,
//! preedit, commit, and surrounding-text deletion directly to host `AgentBridge`.

use tokio::sync::mpsc;
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::wp::input_method::zv1::client::{
    zwp_input_method_context_v1::{self, ZwpInputMethodContextV1},
    zwp_input_method_v1::{self, ZwpInputMethodV1},
};

use crate::proto::{make_ime_state, pb, spawn_host_client_wake_thread, utf16_delete_to_utf8_bytes};

pub fn run_kwin_im(socket_path: &str) -> Result<(), String> {
    let conn =
        Connection::connect_to_env().map_err(|e| format!("connect KWin WAYLAND_SOCKET: {e}"))?;
    let mut queue: EventQueue<KwinState> = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let (host_tx, mut host_rx) = spawn_host_client_wake_thread(socket_path)?;
    let mut state = KwinState::new(host_tx);

    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("kwin_im roundtrip: {e}"))?;

    loop {
        loop {
            match host_rx.try_recv() {
                Ok(pb::host_to_guest::Payload::ImeUpdate(upd)) => state.apply_ime_update(&upd),
                Ok(
                    pb::host_to_guest::Payload::ClipboardSet(_)
                    | pb::host_to_guest::Payload::DisplayConfig(_),
                ) => {}
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        let _ = conn.flush();

        if let Some(read_guard) = queue.prepare_read() {
            let wl_fd = read_guard.connection_fd();
            let wake_fd = host_rx.wake_fd();
            let mut pfds = [
                rustix::event::PollFd::new(&wl_fd, rustix::event::PollFlags::IN),
                rustix::event::PollFd::new(&wake_fd, rustix::event::PollFlags::IN),
            ];
            match rustix::event::poll(&mut pfds, None) {
                Ok(_) => {
                    let wake_ready = pfds[1].revents().contains(rustix::event::PollFlags::IN);
                    let wl_ready = !pfds[0].revents().is_empty();
                    if wl_ready {
                        if let Err(err) = read_guard.read() {
                            return Err(format!("kwin_im wayland read: {err}"));
                        }
                    } else {
                        drop(read_guard);
                    }
                    if wake_ready {
                        host_rx.drain_wake();
                    }
                }
                Err(rustix::io::Errno::INTR) => drop(read_guard),
                Err(err) => return Err(format!("kwin_im poll: {err}")),
            }
        }
        queue
            .dispatch_pending(&mut state)
            .map_err(|e| format!("kwin_im dispatch: {e}"))?;
    }
}

struct KwinState {
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    im: Option<ZwpInputMethodV1>,
    ctx: Option<ZwpInputMethodContextV1>,
    serial: u32,
    surrounding: String,
    cursor_byte: usize,
    content_hint: u32,
    content_purpose: u32,
}

impl KwinState {
    fn new(host_tx: mpsc::UnboundedSender<pb::GuestToHost>) -> Self {
        Self {
            host_tx,
            im: None,
            ctx: None,
            serial: 0,
            surrounding: String::new(),
            cursor_byte: 0,
            content_hint: 0,
            content_purpose: 0,
        }
    }

    fn apply_ime_update(&mut self, upd: &pb::ImeUpdate) {
        let Some(ctx) = self.ctx.as_ref() else {
            return;
        };
        if upd.delete_before_utf16 > 0 || upd.delete_after_utf16 > 0 {
            let (before, after) = utf16_delete_to_utf8_bytes(
                &self.surrounding,
                self.cursor_byte,
                upd.delete_before_utf16,
                upd.delete_after_utf16,
            );
            let total = before.saturating_add(after);
            if total > 0 {
                ctx.delete_surrounding_text(-(before as i32), total);
            }
        }
        if !upd.preedit_text.is_empty() {
            ctx.preedit_cursor(upd.preedit_text.len() as i32);
            ctx.preedit_string(
                self.serial,
                upd.preedit_text.clone(),
                upd.preedit_text.clone(),
            );
        } else if upd.clear_preedit {
            ctx.preedit_cursor(0);
            ctx.preedit_string(self.serial, String::new(), String::new());
        }
        if !upd.commit_text.is_empty() {
            ctx.commit_string(self.serial, upd.commit_text.clone());
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for KwinState {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "zwp_input_method_v1"
            && state.im.is_none()
        {
            state.im = Some(reg.bind::<ZwpInputMethodV1, _, _>(name, 1, qh, ()));
        }
    }
}

impl Dispatch<ZwpInputMethodV1, ()> for KwinState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV1,
        event: zwp_input_method_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v1::Event::Activate { id } => {
                if let Some(prev) = state.ctx.replace(id) {
                    prev.destroy();
                }
                state.surrounding.clear();
                state.cursor_byte = 0;
                state.content_hint = 0;
                state.content_purpose = 0;
                let _ = state.host_tx.send(make_ime_state(true, 0, 0, 0, 0, 0, 0));
            }
            zwp_input_method_v1::Event::Deactivate { context } => {
                context.destroy();
                state.ctx = None;
                let _ = state.host_tx.send(make_ime_state(false, 0, 0, 0, 0, 0, 0));
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(KwinState, ZwpInputMethodV1, [
        zwp_input_method_v1::EVT_ACTIVATE_OPCODE => (ZwpInputMethodContextV1, ()),
    ]);
}

impl Dispatch<ZwpInputMethodContextV1, ()> for KwinState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodContextV1,
        event: zwp_input_method_context_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_context_v1::Event::SurroundingText { text, cursor, .. } => {
                state.surrounding = text;
                state.cursor_byte = cursor as usize;
            }
            zwp_input_method_context_v1::Event::ContentType { hint, purpose } => {
                state.content_hint = hint;
                state.content_purpose = purpose;
                if state.ctx.is_some() {
                    let _ = state
                        .host_tx
                        .send(make_ime_state(true, 0, 0, 0, 0, purpose, hint));
                }
            }
            zwp_input_method_context_v1::Event::CommitState { serial } => {
                state.serial = serial;
            }
            _ => {}
        }
    }
}
