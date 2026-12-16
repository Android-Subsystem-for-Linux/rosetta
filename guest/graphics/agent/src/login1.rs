//! Minimal `org.freedesktop.login1` session broker for container-local Wayland compositors
//! (`phoc`/wlroots via `libseat`, `kwin_wayland`, `mutter`/`gnome-shell`).
//!
//! Writes `/run/systemd/{seats/seat0,sessions/1,users/<uid>}` (never creating `/run/systemd/system`)
//! so `libsystemd`'s `sd-login` functions recognize the active graphical session, and serves
//! `TakeControl`/`TakeDevice` over system D-Bus strictly allowlisted to DRM (226) and evdev (13).

use std::fs;
use std::path::Path;

pub const DRM_MAJOR: u32 = 226;
pub const INPUT_MAJOR: u32 = 13;

/// Maps an allowlisted `(major, minor)` device number to its Linux character device node.
/// Rejects all non-DRM/non-input majors so `TakeDevice` cannot be abused to open arbitrary files.
pub fn device_path_for_dev(major: u32, minor: u32) -> Option<String> {
    match (major, minor) {
        (DRM_MAJOR, 0) => Some("/dev/dri/card0".into()),
        (DRM_MAJOR, 128) => Some("/dev/dri/renderD128".into()),
        (INPUT_MAJOR, m @ 64..=95) => Some(format!("/dev/input/event{}", m - 64)),
        _ => None,
    }
}

pub fn format_sd_seat(uid: u32) -> String {
    format!(
        "IS_SEAT0=1\nCAN_MULTI_SESSION=0\nCAN_TTY=1\nCAN_GRAPHICAL=1\nACTIVE=1\nACTIVE_UID={uid}\nSESSIONS=1\nUIDS={uid}\n"
    )
}

pub fn format_sd_session(uid: u32, user: &str, runtime_dir: &str) -> String {
    format!(
        "UID={uid}\nUSER={user}\nACTIVE=1\nSTATE=active\nREMOTE=0\nTYPE=wayland\nCLASS=user\nSCOPE=session-1.scope\nSEAT=seat0\nVTNR=1\nRUNTIME={runtime_dir}\n"
    )
}

pub fn format_sd_user(uid: u32, runtime_dir: &str) -> String {
    format!(
        "NAME={uid}\nSTATE=active\nRUNTIME={runtime_dir}\nDISPLAY=1\nSESSIONS=1\nSEATS=seat0\nACTIVE_SESSIONS=1\nACTIVE_SEATS=seat0\n"
    )
}

pub fn write_sd_login_state(
    root: &Path,
    uid: u32,
    user: &str,
    runtime_dir: &str,
) -> Result<(), String> {
    let seats = root.join("seats");
    let sessions = root.join("sessions");
    let users = root.join("users");
    for dir in [&seats, &sessions, &users] {
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    fs::write(seats.join("seat0"), format_sd_seat(uid))
        .map_err(|e| format!("write seat0 state: {e}"))?;
    fs::write(
        sessions.join("1"),
        format_sd_session(uid, user, runtime_dir),
    )
    .map_err(|e| format!("write session 1 state: {e}"))?;
    fs::write(
        users.join(uid.to_string()),
        format_sd_user(uid, runtime_dir),
    )
    .map_err(|e| format!("write user {uid} state: {e}"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn run_session_broker() -> Result<(), String> {
    use std::env;
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    use zbus::OwnedObjectPath;
    use zbus::connection::Builder;
    use zbus::object_server::SignalEmitter;

    const READY_PATH: &str = "/run/asl/login1.ready";
    const SEAT_PATH: &str = "/org/freedesktop/login1/seat/seat0";
    const SESSION_PATH: &str = "/org/freedesktop/login1/session/_31";

    let uid = env::var("ASL_SESSION_UID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or_else(|| rustix::process::getuid().as_raw());
    let user = env::var("ASL_SESSION_USER")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("USER").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| {
            if uid == 0 {
                "root".into()
            } else {
                uid.to_string()
            }
        });
    let runtime_dir = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{uid}"));

    // Populate /run/systemd/{seats,sessions,users} ONLY; never create /run/systemd/system.
    write_sd_login_state(Path::new("/run/systemd"), uid, &user, &runtime_dir)?;
    start_journal_stdout_sink();

    type SessionEntry = (String, u32, String, String, OwnedObjectPath);

    #[derive(Clone)]
    struct LoginManager {
        uid: u32,
        user: String,
    }

    #[allow(
        clippy::unused_self,
        reason = "zbus::interface methods require a &self receiver"
    )]
    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl LoginManager {
        fn get_session(&self, _id: &str) -> zbus::fdo::Result<OwnedObjectPath> {
            OwnedObjectPath::try_from(SESSION_PATH)
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        }

        fn get_session_by_pid(&self, _pid: u32) -> zbus::fdo::Result<OwnedObjectPath> {
            OwnedObjectPath::try_from(SESSION_PATH)
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        }

        fn get_seat(&self, _id: &str) -> zbus::fdo::Result<OwnedObjectPath> {
            OwnedObjectPath::try_from(SEAT_PATH)
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        }

        fn get_user(&self, uid: u32) -> zbus::fdo::Result<OwnedObjectPath> {
            OwnedObjectPath::try_from(format!("/org/freedesktop/login1/user/_{uid}"))
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        }

        fn get_user_by_pid(&self, _pid: u32) -> zbus::fdo::Result<OwnedObjectPath> {
            OwnedObjectPath::try_from(format!("/org/freedesktop/login1/user/_{}", self.uid))
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        }

        fn list_sessions(&self) -> zbus::fdo::Result<Vec<SessionEntry>> {
            let path = OwnedObjectPath::try_from(SESSION_PATH)
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
            Ok(vec![(
                "1".into(),
                self.uid,
                self.user.clone(),
                "seat0".into(),
                path,
            )])
        }

        fn list_seats(&self) -> zbus::fdo::Result<Vec<(String, OwnedObjectPath)>> {
            let path = OwnedObjectPath::try_from(SEAT_PATH)
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
            Ok(vec![("seat0".into(), path)])
        }

        fn activate_session(&self, _id: &str) {}

        fn inhibit(
            &self,
            _what: &str,
            _who: &str,
            _why: &str,
            _mode: &str,
        ) -> zbus::fdo::Result<zbus::OwnedFd> {
            let (rd, _wr) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                .map_err(|e| zbus::fdo::Error::Failed(format!("pipe: {e}")))?;
            Ok(zbus::OwnedFd::from(rd))
        }
    }

    #[derive(Clone)]
    struct LoginSeat;

    #[allow(
        clippy::unused_self,
        reason = "zbus::interface methods require a &self receiver"
    )]
    #[zbus::interface(name = "org.freedesktop.login1.Seat")]
    impl LoginSeat {
        #[zbus(property)]
        fn id(&self) -> String {
            "seat0".into()
        }

        #[zbus(property)]
        fn can_graphical(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_tty(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_multi_session(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn active_session(&self) -> (String, OwnedObjectPath) {
            (
                "1".into(),
                OwnedObjectPath::try_from(SESSION_PATH).expect("valid static path"),
            )
        }

        #[zbus(property)]
        fn sessions(&self) -> Vec<(String, OwnedObjectPath)> {
            vec![(
                "1".into(),
                OwnedObjectPath::try_from(SESSION_PATH).expect("valid static path"),
            )]
        }

        fn switch_to(&self, _vtnr: u32) {}

        fn activate_session(&self, _id: &str) {}
    }

    #[derive(Clone)]
    struct LoginSession {
        uid: u32,
        user: String,
    }

    #[allow(
        clippy::unused_self,
        reason = "zbus::interface methods require a &self receiver"
    )]
    #[zbus::interface(name = "org.freedesktop.login1.Session")]
    impl LoginSession {
        #[zbus(property)]
        fn id(&self) -> String {
            "1".into()
        }

        #[zbus(property)]
        fn user(&self) -> (u32, OwnedObjectPath) {
            let p = format!("/org/freedesktop/login1/user/_{}", self.uid);
            (
                self.uid,
                OwnedObjectPath::try_from(p).expect("valid user path"),
            )
        }

        #[zbus(property)]
        fn name(&self) -> String {
            self.user.clone()
        }

        #[zbus(property, name = "VTNr")]
        fn vtnr(&self) -> u32 {
            1
        }

        #[zbus(property)]
        fn seat(&self) -> (String, OwnedObjectPath) {
            (
                "seat0".into(),
                OwnedObjectPath::try_from(SEAT_PATH).expect("valid seat path"),
            )
        }

        #[zbus(property)]
        fn display(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn remote(&self) -> bool {
            false
        }

        #[zbus(property, name = "Type")]
        fn session_type(&self) -> String {
            "wayland".into()
        }

        #[zbus(property)]
        fn class(&self) -> String {
            "user".into()
        }

        #[zbus(property)]
        fn state(&self) -> String {
            "active".into()
        }

        #[zbus(property)]
        fn active(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn locked_hint(&self) -> bool {
            false
        }

        fn take_control(&self, _force: bool) {}

        fn release_control(&self) {}

        fn take_device(&self, major: u32, minor: u32) -> zbus::fdo::Result<(zbus::OwnedFd, bool)> {
            let Some(path) = device_path_for_dev(major, minor) else {
                return Err(zbus::fdo::Error::AccessDenied(format!(
                    "device {major}:{minor} is outside DRM/evdev allowlist"
                )));
            };
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&path)
                .map_err(|e| zbus::fdo::Error::Failed(format!("open {path}: {e}")))?;
            let fd = std::os::fd::OwnedFd::from(file);
            Ok((zbus::OwnedFd::from(fd), false))
        }

        fn release_device(&self, _major: u32, _minor: u32) {}

        fn pause_device_complete(&self, _major: u32, _minor: u32) {}

        fn activate(&self) {}

        fn set_type(&self, _session_type: &str) {}

        fn set_brightness(&self, _subsystem: &str, _name: &str, _brightness: u32) {}

        #[zbus(signal)]
        async fn pause_device(
            emitter: &SignalEmitter<'_>,
            major: u32,
            minor: u32,
            kind: &str,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn resume_device(
            emitter: &SignalEmitter<'_>,
            major: u32,
            minor: u32,
            fd: zbus::OwnedFd,
        ) -> zbus::Result<()>;
    }

    #[derive(Clone)]
    struct LoginUser {
        uid: u32,
        user: String,
        runtime_dir: String,
    }

    #[allow(
        clippy::unused_self,
        reason = "zbus::interface methods require a &self receiver"
    )]
    #[zbus::interface(name = "org.freedesktop.login1.User")]
    impl LoginUser {
        #[zbus(property, name = "UID")]
        fn uid(&self) -> u32 {
            self.uid
        }

        #[zbus(property)]
        fn name(&self) -> String {
            self.user.clone()
        }

        #[zbus(property)]
        fn runtime_path(&self) -> String {
            self.runtime_dir.clone()
        }

        #[zbus(property)]
        fn state(&self) -> String {
            "active".into()
        }

        #[zbus(property)]
        fn display(&self) -> (String, OwnedObjectPath) {
            (
                "1".into(),
                OwnedObjectPath::try_from(SESSION_PATH).expect("valid static path"),
            )
        }

        #[zbus(property)]
        fn sessions(&self) -> Vec<(String, OwnedObjectPath)> {
            vec![(
                "1".into(),
                OwnedObjectPath::try_from(SESSION_PATH).expect("valid static path"),
            )]
        }
    }

    zbus::block_on(async move {
        let session = LoginSession {
            uid,
            user: user.clone(),
        };
        let login_user = LoginUser {
            uid,
            user: user.clone(),
            runtime_dir: runtime_dir.clone(),
        };
        let user_path = format!("/org/freedesktop/login1/user/_{uid}");
        let _conn = Builder::system()
            .name("org.freedesktop.login1")
            .serve_at("/org/freedesktop/login1", LoginManager { uid, user })
            .serve_at(SEAT_PATH, LoginSeat)
            .serve_at(SESSION_PATH, session.clone())
            .serve_at("/org/freedesktop/login1/session/1", session.clone())
            .serve_at("/org/freedesktop/login1/session/auto", session)
            .serve_at(user_path, login_user)
            .build()
            .await
            .map_err(|e| format!("connect system bus for login1: {e}"))?;

        let _ = fs::create_dir_all("/run/asl");
        fs::write(READY_PATH, "ready\n").map_err(|e| format!("write {READY_PATH}: {e}"))?;

        std::future::pending::<()>().await;
        Ok(())
    })
}

/// Minimal `/run/systemd/journal/stdout` stream sink so unmodified session wrappers that call
/// `systemd-cat` (such as Debian's `phosh-session`) work without a running systemd-journald.
#[cfg(target_os = "linux")]
fn start_journal_stdout_sink() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};

    const SOCKET_PATH: &str = "/run/systemd/journal/stdout";
    if UnixStream::connect(SOCKET_PATH).is_ok() {
        return;
    }
    if fs::create_dir_all("/run/systemd/journal").is_err() {
        return;
    }
    let _ = fs::remove_file(SOCKET_PATH);
    let Ok(listener) = UnixListener::bind(SOCKET_PATH) else {
        return;
    };
    let _ = fs::set_permissions(
        SOCKET_PATH,
        std::os::unix::fs::PermissionsExt::from_mode(0o666),
    );
    let _ = std::thread::Builder::new()
        .name("asl-journal-sink".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let mut ident = String::new();
                    let _ = reader.read_line(&mut ident);
                    let ident = ident.trim();
                    let tag = if ident.is_empty() { "session" } else { ident };
                    // sd_journal_stream_fd writes a 7-line header before log lines.
                    let mut line = String::new();
                    for _ in 0..6 {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                    }
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => eprint!("[{tag}] {line}"),
                        }
                    }
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_allowlist_permits_only_drm_and_evdev() {
        assert_eq!(
            device_path_for_dev(226, 0).as_deref(),
            Some("/dev/dri/card0")
        );
        assert_eq!(
            device_path_for_dev(226, 128).as_deref(),
            Some("/dev/dri/renderD128")
        );
        assert_eq!(
            device_path_for_dev(13, 64).as_deref(),
            Some("/dev/input/event0")
        );
        assert_eq!(
            device_path_for_dev(13, 67).as_deref(),
            Some("/dev/input/event3")
        );
        // Arbitrary block/tty/mem majors must be rejected.
        assert_eq!(device_path_for_dev(1, 3), None);
        assert_eq!(device_path_for_dev(4, 1), None);
        assert_eq!(device_path_for_dev(13, 63), None);
    }

    #[test]
    fn sd_login_state_writer_creates_expected_files_without_systemd_system() {
        let dir = std::env::temp_dir().join(format!("asl-login1-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        write_sd_login_state(&dir, 1000, "alice", "/run/user/1000").unwrap();
        assert!(dir.join("seats/seat0").exists());
        assert!(dir.join("sessions/1").exists());
        assert!(dir.join("users/1000").exists());
        assert!(!dir.join("system").exists());
        let seat = fs::read_to_string(dir.join("seats/seat0")).unwrap();
        assert!(seat.contains("ACTIVE_UID=1000"));
        assert!(seat.contains("UIDS=1000"));
        let session = fs::read_to_string(dir.join("sessions/1")).unwrap();
        assert!(session.contains("TYPE=wayland"));
        assert!(session.contains("SEAT=seat0"));
        assert!(session.contains("UID=1000"));
        assert!(session.contains("USER=alice"));
        let _ = fs::remove_dir_all(&dir);
    }
}
