//! GNOME Shell integration:
//! 1. `run_gnome_display_bridge`: claims `org.asl.DisplayBridge` on session D-Bus for the
//!    `asl-bridge@asl.local` GNOME Shell extension (bidirectional clipboard + manual OSK toggle).
//! 2. `run_ibus_engine` (`--ibus`): registers `asl-ime` on the IBus D-Bus socket so GNOME Shell
//!    routes both Wayland (`text-input-v3`) and Xwayland text input through Android's native IME.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use zbus::connection::Builder;
use zbus::object_server::SignalEmitter;
use zbus::{OwnedObjectPath, OwnedVariant, Str, Variant};

use crate::proto::{
    CursorRect, ReportedImeKey, make_clipboard_changed, make_ime_state, make_manual_ime_toggle, pb,
    spawn_host_client, utf16_delete_to_chars,
};

pub async fn run_gnome_display_bridge(
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    mut host_rx: mpsc::UnboundedReceiver<pb::host_to_guest::Payload>,
) -> Result<(), String> {
    struct DisplayBridgeIface {
        host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
        stage_size: Arc<Mutex<(i32, i32)>>,
    }

    #[zbus::interface(name = "org.asl.DisplayBridge")]
    impl DisplayBridgeIface {
        fn report_clipboard(&self, mime_type: String, data: Vec<u8>) {
            let _ = self.host_tx.send(make_clipboard_changed(mime_type, data));
        }

        fn report_manual_ime_toggle(&self, show: bool) {
            let _ = self.host_tx.send(make_manual_ime_toggle(show));
        }

        async fn report_stage_size(
            &self,
            #[zbus(connection)] conn: &zbus::Connection,
            width: i32,
            height: i32,
        ) {
            if width <= 0 || height <= 0 {
                return;
            }
            let changed = {
                let mut guard = self
                    .stage_size
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *guard == (width, height) {
                    false
                } else {
                    *guard = (width, height);
                    true
                }
            };
            if changed {
                let _ = conn
                    .call_method(
                        Some("org.asl.IbusStageTarget"),
                        "/org/asl/IbusStageTarget",
                        Some("org.asl.IbusStageTarget"),
                        "SetStageSize",
                        &(width, height),
                    )
                    .await;
            }
        }

        fn get_stage_size(&self) -> (i32, i32) {
            *self
                .stage_size
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        #[zbus(signal)]
        async fn set_clipboard(
            emitter: &SignalEmitter<'_>,
            mime_type: &str,
            data: &[u8],
        ) -> zbus::Result<()>;
    }

    let conn = Builder::session()
        .name("org.asl.DisplayBridge")
        .serve_at(
            "/org/asl/DisplayBridge",
            DisplayBridgeIface {
                host_tx,
                stage_size: Arc::new(Mutex::new((0, 0))),
            },
        )
        .build()
        .await
        .map_err(|e| format!("connect session bus for org.asl.DisplayBridge: {e}"))?;

    let iface_ref = conn
        .object_server()
        .interface::<_, DisplayBridgeIface>("/org/asl/DisplayBridge")
        .await
        .map_err(|e| format!("lookup org.asl.DisplayBridge iface: {e}"))?;

    while let Some(msg) = host_rx.recv().await {
        if let pb::host_to_guest::Payload::ClipboardSet(cb) = msg {
            let mime = if cb.mime_type.is_empty() {
                "text/plain;charset=utf-8"
            } else {
                cb.mime_type.as_str()
            };
            let _ =
                DisplayBridgeIface::set_clipboard(iface_ref.signal_emitter(), mime, &cb.data).await;
        }
    }
    Ok(())
}

#[derive(Default)]
struct IbusEngineState {
    focused: bool,
    has_raw_cursor: bool,
    cursor_x: i32,
    cursor_y: i32,
    cursor_w: i32,
    cursor_h: i32,
    stage_size: Option<(i32, i32)>,
    fallback_display_size: Option<(i32, i32)>,
    purpose: u32,
    hint: u32,
    surrounding: String,
    cursor_byte: usize,
    reported: Option<ReportedImeKey>,
}

impl IbusEngineState {
    fn normalized_cursor(&self) -> Option<CursorRect> {
        if !self.focused || !self.has_raw_cursor {
            return None;
        }
        let (sw, sh) = self.stage_size.or(self.fallback_display_size)?;
        CursorRect::from_display_coords(
            self.cursor_x,
            self.cursor_y,
            self.cursor_w,
            self.cursor_h,
            sw,
            sh,
        )
    }
}

fn discover_ibus_address() -> Result<String, String> {
    if let Ok(addr) = env::var("IBUS_ADDRESS")
        && !addr.is_empty()
    {
        return Ok(addr);
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/root".into());
    let bus_dir = PathBuf::from(home).join(".config/ibus/bus");
    if let Ok(entries) = fs::read_dir(&bus_dir) {
        for entry in entries.flatten() {
            if let Ok(text) = fs::read_to_string(entry.path()) {
                for line in text.lines() {
                    if let Some(addr) = line.strip_prefix("IBUS_ADDRESS=") {
                        let trimmed = addr.trim().trim_matches('\'').trim_matches('"');
                        if !trimmed.is_empty() {
                            return Ok(trimmed.to_owned());
                        }
                    }
                }
            }
        }
    }
    Err("unable to discover IBus D-Bus address".into())
}

fn ibus_text_variant(text: &str) -> OwnedVariant {
    // Standard IBusText D-Bus struct serialized inside a variant: (sa{sv}sv)
    // where field 0 is "IBusText", field 1 is attachment map, field 2 is UTF-8 text,
    // and field 3 is an empty IBusAttrList variant.
    let empty_attachments: HashMap<String, Variant<'_>> = HashMap::new();
    let empty_attrs: Vec<Variant<'_>> = Vec::new();
    let attr_list = Variant::from((
        Str::from_static("IBusAttrList"),
        HashMap::<String, Variant<'_>>::new(),
        empty_attrs,
    ));
    let ibus_text = Variant::from((
        Str::from_static("IBusText"),
        empty_attachments,
        text.to_owned(),
        attr_list,
    ));
    OwnedVariant::try_from(ibus_text).expect("valid IBusText variant")
}

pub async fn run_ibus_engine(socket_path: &str) -> Result<(), String> {
    const ENGINE_PATH: &str = "/org/freedesktop/IBus/Engine/1";
    const FACTORY_PATH: &str = "/org/freedesktop/IBus/Factory";

    struct IbusFactory;

    #[allow(
        clippy::unused_self,
        reason = "zbus::interface methods require a &self receiver"
    )]
    #[zbus::interface(name = "org.freedesktop.IBus.Factory")]
    impl IbusFactory {
        fn create_engine(&self, _name: &str) -> zbus::fdo::Result<OwnedObjectPath> {
            OwnedObjectPath::try_from(ENGINE_PATH)
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        }

        fn destroy(&self) {}
    }

    struct IbusEngine {
        host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
        state: Arc<Mutex<IbusEngineState>>,
        debug: bool,
    }

    impl IbusEngine {
        fn emit_state(&self, st: &mut IbusEngineState) {
            let cursor = st.normalized_cursor();
            let next = ReportedImeKey::new(st.focused, cursor, st.purpose, st.hint);
            if st.reported == Some(next) {
                return;
            }
            st.reported = Some(next);
            let _ = self
                .host_tx
                .send(make_ime_state(st.focused, cursor, st.purpose, st.hint));
        }
    }

    #[allow(
        clippy::unused_self,
        reason = "zbus::interface methods require a &self receiver"
    )]
    #[zbus::interface(name = "org.freedesktop.IBus.Engine")]
    impl IbusEngine {
        fn process_key_event(&self, _keyval: u32, _keycode: u32, _state: u32) -> bool {
            // Let evdev hardware/shortcut keys flow directly to the focused application.
            false
        }

        fn focus_in(&self) {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.focused = true;
            self.emit_state(&mut st);
        }

        fn focus_in_id(&self, _object_path: &str, _client: &str) {
            self.focus_in();
        }

        fn focus_out(&self) {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.focused = false;
            st.has_raw_cursor = false;
            self.emit_state(&mut st);
        }

        fn focus_out_id(&self, _object_path: &str) {
            self.focus_out();
        }

        fn enable(&self) {}

        fn disable(&self) {
            self.focus_out();
        }

        fn reset(&self) {}

        fn set_cursor_location(&self, x: i32, y: i32, w: i32, h: i32) {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.has_raw_cursor = w > 0 || h > 0 || x > 0 || y > 0;
            st.cursor_x = x;
            st.cursor_y = y;
            st.cursor_w = w;
            st.cursor_h = h;
            if self.debug {
                eprintln!(
                    "asl-guest-agent: ibus cursor=({x},{y},{w},{h}) stage={:?} fallback={:?}",
                    st.stage_size, st.fallback_display_size
                );
            }
            if st.focused {
                self.emit_state(&mut st);
            }
        }

        fn set_content_type(&self, purpose: u32, hints: u32) {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.purpose = purpose;
            st.hint = hints;
            if st.focused {
                self.emit_state(&mut st);
            }
        }

        fn set_surrounding_text(&self, text: OwnedVariant, cursor_pos: u32, _anchor_pos: u32) {
            if let Ok((_, _, s, _)) =
                <(String, HashMap<String, OwnedVariant>, String, OwnedVariant)>::try_from(text)
            {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let byte_pos = s
                    .char_indices()
                    .nth(cursor_pos as usize)
                    .map_or(s.len(), |(idx, _)| idx);
                st.surrounding = s;
                st.cursor_byte = byte_pos;
            }
        }

        fn set_capabilities(&self, _caps: u32) {}

        fn destroy(&self) {}

        #[zbus(signal)]
        async fn commit_text(emitter: &SignalEmitter<'_>, text: OwnedVariant) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn update_preedit_text(
            emitter: &SignalEmitter<'_>,
            text: OwnedVariant,
            cursor_pos: u32,
            visible: bool,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn delete_surrounding_text(
            emitter: &SignalEmitter<'_>,
            offset: i32,
            nchars: u32,
        ) -> zbus::Result<()>;
    }

    let addr = discover_ibus_address()?;
    let mut host = spawn_host_client(socket_path);
    let state = Arc::new(Mutex::new(IbusEngineState::default()));
    let debug = std::env::var_os("ASL_AGENT_DEBUG").is_some();

    let stage_state = Arc::clone(&state);
    let stage_tx = host.tx.clone();
    tokio::spawn(watch_gnome_stage_size(stage_state, stage_tx));

    let conn = Builder::address(addr.as_str())
        .name("org.asl.IBus.Bridge")
        .serve_at(FACTORY_PATH, IbusFactory)
        .serve_at(
            ENGINE_PATH,
            IbusEngine {
                host_tx: host.tx.clone(),
                state: Arc::clone(&state),
                debug,
            },
        )
        .build()
        .await
        .map_err(|e| format!("connect ibus daemon at {addr}: {e}"))?;

    let engine_ref = conn
        .object_server()
        .interface::<_, IbusEngine>(ENGINE_PATH)
        .await
        .map_err(|e| format!("lookup ibus engine iface: {e}"))?;

    while let Some(msg) = host.rx.recv().await {
        match msg {
            pb::host_to_guest::Payload::DisplayConfig(cfg) => {
                if cfg.width > 0 && cfg.height > 0 {
                    let scale = if cfg.scale.is_finite() && cfg.scale > 0.0 {
                        cfg.scale
                    } else {
                        1.0
                    };
                    let lw = (cfg.width as f32 / scale).round() as i32;
                    let lh = (cfg.height as f32 / scale).round() as i32;
                    if lw > 0 && lh > 0 {
                        let mut st = state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.fallback_display_size = Some((lw, lh));
                    }
                }
            }
            pb::host_to_guest::Payload::ClipboardSet(_)
            | pb::host_to_guest::Payload::ImeOcclusion(_) => {}
            pb::host_to_guest::Payload::ImeUpdate(upd) => {
                let (focused, surrounding, cursor_byte) = {
                    let st = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (st.focused, st.surrounding.clone(), st.cursor_byte)
                };
                if !focused {
                    continue;
                }
                let emitter = engine_ref.signal_emitter();
                if upd.delete_before_utf16 > 0 || upd.delete_after_utf16 > 0 {
                    let (offset, nchars) = utf16_delete_to_chars(
                        &surrounding,
                        cursor_byte,
                        upd.delete_before_utf16,
                        upd.delete_after_utf16,
                    );
                    if nchars > 0 {
                        let _ = IbusEngine::delete_surrounding_text(emitter, offset, nchars).await;
                    }
                }
                if !upd.preedit_text.is_empty() {
                    let chars = upd.preedit_text.chars().count() as u32;
                    let _ = IbusEngine::update_preedit_text(
                        emitter,
                        ibus_text_variant(&upd.preedit_text),
                        chars,
                        true,
                    )
                    .await;
                } else if upd.clear_preedit {
                    let _ =
                        IbusEngine::update_preedit_text(emitter, ibus_text_variant(""), 0, false)
                            .await;
                }
                if !upd.commit_text.is_empty() {
                    let _ =
                        IbusEngine::commit_text(emitter, ibus_text_variant(&upd.commit_text)).await;
                }
            }
        }
    }
    Ok(())
}

async fn watch_gnome_stage_size(
    state: Arc<Mutex<IbusEngineState>>,
    host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
) {
    fn apply_stage_size(
        state: &Arc<Mutex<IbusEngineState>>,
        host_tx: &mpsc::UnboundedSender<pb::GuestToHost>,
        w: i32,
        h: i32,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let mut st = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.stage_size = Some((w, h));
        if st.focused {
            let cursor = st.normalized_cursor();
            let next = ReportedImeKey::new(st.focused, cursor, st.purpose, st.hint);
            if st.reported != Some(next) {
                st.reported = Some(next);
                let _ = host_tx.send(make_ime_state(st.focused, cursor, st.purpose, st.hint));
            }
        }
    }

    struct StageTarget {
        state: Arc<Mutex<IbusEngineState>>,
        host_tx: mpsc::UnboundedSender<pb::GuestToHost>,
    }

    #[zbus::interface(name = "org.asl.IbusStageTarget")]
    impl StageTarget {
        fn set_stage_size(&self, width: i32, height: i32) {
            apply_stage_size(&self.state, &self.host_tx, width, height);
        }
    }

    let target = StageTarget {
        state: Arc::clone(&state),
        host_tx: host_tx.clone(),
    };
    let Ok(session) = Builder::session()
        .name("org.asl.IbusStageTarget")
        .serve_at("/org/asl/IbusStageTarget", target)
        .build()
        .await
    else {
        return;
    };

    if let Ok(reply) = session
        .call_method(
            Some("org.asl.DisplayBridge"),
            "/org/asl/DisplayBridge",
            Some("org.asl.DisplayBridge"),
            "GetStageSize",
            &(),
        )
        .await
        && let Ok((w, h)) = reply.body().deserialize::<(i32, i32)>()
    {
        apply_stage_size(&state, &host_tx, w, h);
    }

    std::future::pending::<()>().await;
}
