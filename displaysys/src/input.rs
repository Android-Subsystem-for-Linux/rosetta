//! Non-blocking SEQPACKET Unix socket server delivering Linux `struct input_event`
//! batches from Android DisplayActivity to the guest compositor (wlroots-rosetta).

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use log::{info, warn};
use rustix::event::{EventfdFlags, eventfd};
use rustix::io::write as fd_write;
use rustix::net::{
    AddressFamily, SendFlags, SocketAddrUnix, SocketFlags, SocketType, accept_with, bind, listen,
    send, socket_with,
};

pub struct InputServer {
    socket_path: PathBuf,
    client: Arc<Mutex<Option<OwnedFd>>>,
    stop_flag: Arc<AtomicBool>,
    wake_fd: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl InputServer {
    pub fn start(socket_path: PathBuf) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket_path);
        let listener = bind_seqpacket_listener(&socket_path)?;
        let wake_fd = Arc::new(
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
                .map_err(|e| format!("input eventfd: {e}"))?,
        );
        let client: Arc<Mutex<Option<OwnedFd>>> = Arc::new(Mutex::new(None));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let accept_client = Arc::clone(&client);
        let accept_stop = Arc::clone(&stop_flag);
        let accept_wake = Arc::clone(&wake_fd);
        let path_label = socket_path.display().to_string();
        let thread = thread::Builder::new()
            .name("rosetta-input".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    accept_wake,
                    accept_client,
                    accept_stop,
                    &path_label,
                )
            })
            .map_err(|e| format!("spawn input thread: {e}"))?;

        Ok(Self {
            socket_path,
            client,
            stop_flag,
            wake_fd,
            thread: Some(thread),
        })
    }

    /// Sends one or more packed 24-byte `struct input_event` records without blocking the caller.
    pub fn send_events(&self, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let mut guard = self.client.lock().unwrap_or_else(|e| e.into_inner());
        let Some(fd) = guard.as_ref() else {
            return;
        };
        if let Err(err) = send(fd, payload, SendFlags::DONTWAIT | SendFlags::NOSIGNAL)
            && err != rustix::io::Errno::AGAIN
            && err != rustix::io::Errno::WOULDBLOCK
        {
            warn!("input socket send failed ({err}); dropping client");
            *guard = None;
        }
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = fd_write(&*self.wake_fd, &1u64.to_ne_bytes());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        *self.client.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for InputServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bind_seqpacket_listener(path: &Path) -> Result<OwnedFd, String> {
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .map_err(|e| format!("input socket({}): {e}", path.display()))?;
    let addr =
        SocketAddrUnix::new(path).map_err(|e| format!("input addr({}): {e}", path.display()))?;
    bind(&fd, &addr).map_err(|e| format!("input bind({}): {e}", path.display()))?;
    listen(&fd, 4).map_err(|e| format!("input listen({}): {e}", path.display()))?;
    Ok(fd)
}

fn accept_loop(
    listener: OwnedFd,
    wake_fd: Arc<OwnedFd>,
    client: Arc<Mutex<Option<OwnedFd>>>,
    stop_flag: Arc<AtomicBool>,
    label: &str,
) {
    let mut pfds = [
        libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    while !stop_flag.load(Ordering::Acquire) {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        // SAFETY: `pfds` points to 2 initialized `pollfd` structs for the duration of `poll`.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            warn!("input poll({label}) failed: {err}");
            break;
        }
        if stop_flag.load(Ordering::Acquire) || (pfds[1].revents & libc::POLLIN) != 0 {
            break;
        }
        if (pfds[0].revents & libc::POLLIN) != 0 {
            match accept_with(&listener, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK) {
                Ok(conn) => {
                    info!("input client connected on {label}");
                    *client.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn);
                }
                Err(rustix::io::Errno::AGAIN) | Err(rustix::io::Errno::INTR) => {}
                Err(err) => warn!("input accept({label}) failed: {err}"),
            }
        }
    }
}
