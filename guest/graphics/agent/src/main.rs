//! `asl-guest-agent`: unified guest display & session helper for ASL's exclusive virtual DRM/KMS
//! display stack.
//!
//! Modes:
//! - `--session-broker`: provides minimal `org.freedesktop.login1` (`Manager`/`Seat`/`Session`,
//!   `TakeDevice` allowlisted to DRM & evdev) and `/run/systemd/{seats,sessions,users}` state.
//! - `--kwin-im`: KWin Wayland virtual keyboard process (`zwp_input_method_v1` over `WAYLAND_SOCKET`).
//! - `--ibus`: IBus component engine (`org.freedesktop.IBus.{Factory,Engine}`) for GNOME Shell.
//! - default / `--desktop=<phosh|plasma|gnome|generic>`: desktop bridge serving Wayland IME v2,
//!   Wayland data-control clipboard (`ext_data_control_v1` / `zwlr_data_control_v1`), Phosh
//!   `sm.puri.OSK0`, GNOME `org.asl.DisplayBridge`, and Xwayland XIM (`@im=asl`).

// Linux guest agent entrypoints live under `#[cfg(target_os = "linux")]`, while these protocol
// and helper modules also run unit tests on non-Linux hosts.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod journal_sink;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod login1;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod proto;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod vkb;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod xim_server;

#[cfg(target_os = "linux")]
mod ibus;
#[cfg(target_os = "linux")]
mod kwin_im;
#[cfg(target_os = "linux")]
mod wl_ime;
#[cfg(target_os = "linux")]
mod wl_output;

use std::env;
use std::process::ExitCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    SessionBroker,
    KwinIm,
    IbusEngine,
    Desktop(DesktopKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopKind {
    Phosh,
    Plasma,
    Gnome,
    Generic,
}

fn parse_mode(args: &[String]) -> Result<Mode, String> {
    let mut mode = Mode::Desktop(DesktopKind::Generic);
    for arg in args {
        match arg.as_str() {
            "--session-broker" => mode = Mode::SessionBroker,
            "--kwin-im" => mode = Mode::KwinIm,
            "--ibus" => mode = Mode::IbusEngine,
            "--desktop=phosh" => mode = Mode::Desktop(DesktopKind::Phosh),
            "--desktop=plasma" => mode = Mode::Desktop(DesktopKind::Plasma),
            "--desktop=gnome" => mode = Mode::Desktop(DesktopKind::Gnome),
            "--desktop=generic" => mode = Mode::Desktop(DesktopKind::Generic),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(mode)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let mode = match parse_mode(&args) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("asl-guest-agent: {err}");
            return ExitCode::from(2);
        }
    };
    let socket_path =
        env::var("ASL_DISPLAY_AGENT_SOCKET").unwrap_or_else(|_| proto::DEFAULT_AGENT_SOCKET.into());

    #[cfg(target_os = "linux")]
    {
        if let Err(err) = run_linux(mode, &socket_path) {
            eprintln!("asl-guest-agent: {err}");
            return ExitCode::FAILURE;
        }
        ExitCode::SUCCESS
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mode, socket_path);
        eprintln!("asl-guest-agent only runs inside a Linux guest container");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
fn run_linux(mode: Mode, socket_path: &str) -> Result<(), String> {
    match mode {
        Mode::SessionBroker => login1::run_session_broker(),
        Mode::KwinIm => kwin_im::run_kwin_im(socket_path),
        Mode::IbusEngine => ibus::run_ibus_engine(socket_path),
        Mode::Desktop(kind) => run_desktop(kind, socket_path),
    }
}

#[cfg(target_os = "linux")]
fn run_desktop(kind: DesktopKind, socket_path: &str) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("create tokio runtime: {e}"))?;

    rt.block_on(async move {
        let host = proto::spawn_host_client(socket_path);
        let host_tx = host.tx;
        let mut host_rx = host.rx;

        let (wl_tx, wl_rx) = proto::wake_channel()?;
        let (xim_tx, xim_rx) = proto::wake_channel()?;
        let (gnome_tx, gnome_rx) = tokio::sync::mpsc::unbounded_channel();

        if kind == DesktopKind::Gnome {
            let tx_clone = host_tx.clone();
            std::thread::Builder::new()
                .name("asl-gnome-dbus".into())
                .spawn(move || {
                    if let Err(err) = ibus::run_gnome_display_bridge(tx_clone, gnome_rx) {
                        eprintln!("asl-guest-agent: gnome bridge exited: {err}");
                    }
                })
                .map_err(|e| format!("spawn gnome dbus thread: {e}"))?;
        } else {
            let xim_focused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let tx_wl = host_tx.clone();
            let xim_focused_wl = std::sync::Arc::clone(&xim_focused);
            let enable_phosh_osk = kind == DesktopKind::Phosh || kind == DesktopKind::Generic;
            std::thread::Builder::new()
                .name("asl-wayland-bridge".into())
                .spawn(move || {
                    if let Err(err) =
                        wl_ime::run_wayland_bridge(tx_wl, wl_rx, enable_phosh_osk, xim_focused_wl)
                    {
                        eprintln!("asl-guest-agent: wayland bridge exited: {err}");
                    }
                })
                .map_err(|e| format!("spawn wayland bridge thread: {e}"))?;

            let tx_xim = host_tx.clone();
            std::thread::Builder::new()
                .name("asl-xim-server".into())
                .spawn(move || {
                    xim_server::run_xim_loop(&tx_xim, xim_rx, &xim_focused);
                })
                .map_err(|e| format!("spawn xim thread: {e}"))?;
        }

        while let Some(payload) = host_rx.recv().await {
            if kind == DesktopKind::Gnome {
                let _ = gnome_tx.send(payload);
            } else {
                let _ = wl_tx.send(payload.clone());
                let _ = xim_tx.send(payload);
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_mode_parsing_accepts_all_desktop_and_helper_flags() {
        assert_eq!(
            parse_mode(&[]).unwrap(),
            Mode::Desktop(DesktopKind::Generic)
        );
        assert_eq!(
            parse_mode(&["--session-broker".into()]).unwrap(),
            Mode::SessionBroker
        );
        assert_eq!(parse_mode(&["--kwin-im".into()]).unwrap(), Mode::KwinIm);
        assert_eq!(parse_mode(&["--ibus".into()]).unwrap(), Mode::IbusEngine);
        assert_eq!(
            parse_mode(&["--desktop=phosh".into()]).unwrap(),
            Mode::Desktop(DesktopKind::Phosh)
        );
        assert_eq!(
            parse_mode(&["--desktop=plasma".into()]).unwrap(),
            Mode::Desktop(DesktopKind::Plasma)
        );
        assert_eq!(
            parse_mode(&["--desktop=gnome".into()]).unwrap(),
            Mode::Desktop(DesktopKind::Gnome)
        );
        assert!(parse_mode(&["--bogus".into()]).is_err());
    }
}
