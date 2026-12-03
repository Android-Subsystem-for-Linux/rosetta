//! Control-plane SEQPACKET Unix socket server between Android DisplayRole and
//! the guest compositor (wlroots-rosetta). Dispatches 2D shm pool operations,
//! scene presentation, and clipboard/pointer-lock/IME signaling.

use std::io::IoSlice;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use log::{info, warn};
use prost::Message;
use rustix::event::{EventfdFlags, eventfd};
use rustix::io::write as fd_write;
use rustix::net::{
    AddressFamily, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketAddrUnix,
    SocketFlags, SocketType, accept_with, bind, listen, recv, send, sendmsg, socket_with,
};

use crate::bridge::{
    GpuDeviceInfo, ROSETTA_BLEND_NONE, ROSETTA_BLEND_PREMULTIPLIED, ROSETTA_COMPOSE_DEVICE,
    ROSETTA_COMPOSE_SOLID_COLOR, ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, RosettaComposeLayer,
};
use crate::proto::pb::{self, BlendMode, ComposeMode};
use crate::proto::{PROTOCOL_VERSION, PixelRect};
use crate::shm::ShmPool;
use crate::vsync::{PendingScene, VsyncPresenter};

const MAX_CONTROL_PACKET: usize = 256 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct DisplayConfig {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub scale: f32,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale: 1.0,
        }
    }
}

pub trait ControlEvents: Send + Sync {
    fn on_connected(&self, connected: bool);
    fn on_clipboard(&self, mime_type: String, data: Vec<u8>);
    fn on_pointer_lock(&self, locked: bool);
    fn on_ime_state(&self, active: bool, x: i32, y: i32, width: i32, height: i32);
}

pub struct ControlSender {
    client_tx: Mutex<Option<OwnedFd>>,
}

impl ControlSender {
    pub fn new() -> Self {
        Self {
            client_tx: Mutex::new(None),
        }
    }

    fn set_client(&self, fd: Option<OwnedFd>) {
        *self.client_tx.lock().unwrap_or_else(|e| e.into_inner()) = fd;
    }

    pub fn send_message(&self, msg: &pb::HostMessage) {
        let encoded = msg.encode_to_vec();
        let guard = self.client_tx.lock().unwrap_or_else(|e| e.into_inner());
        let Some(fd) = guard.as_ref() else {
            return;
        };
        if let Err(err) = send(fd, &encoded, SendFlags::NOSIGNAL) {
            warn!("control send_message failed: {err}");
        }
    }

    fn send_with_fd(
        &self,
        msg: &pb::HostMessage,
        fd_to_pass: BorrowedFd<'_>,
    ) -> Result<(), String> {
        let encoded = msg.encode_to_vec();
        let guard = self.client_tx.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sock) = guard.as_ref() else {
            return Err("control client disconnected".into());
        };
        let iov = [IoSlice::new(&encoded)];
        let fds = [fd_to_pass];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut cmsg = SendAncillaryBuffer::new(&mut space);
        if !cmsg.push(SendAncillaryMessage::ScmRights(&fds)) {
            return Err("failed to encode SCM_RIGHTS control message".into());
        }
        sendmsg(sock, &iov, &mut cmsg, SendFlags::NOSIGNAL)
            .map(|_| ())
            .map_err(|e| format!("control sendmsg(SCM_RIGHTS): {e}"))
    }
}

pub struct ControlServer {
    socket_path: PathBuf,
    sender: Arc<ControlSender>,
    config: Arc<Mutex<DisplayConfig>>,
    stop_flag: Arc<AtomicBool>,
    wake_fd: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl ControlServer {
    pub fn start(
        socket_path: PathBuf,
        sender: Arc<ControlSender>,
        presenter: Arc<VsyncPresenter>,
        gpu_info: GpuDeviceInfo,
        events: Arc<dyn ControlEvents>,
    ) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket_path);
        let listener = bind_control_listener(&socket_path)?;
        let wake_fd = Arc::new(
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
                .map_err(|e| format!("control eventfd: {e}"))?,
        );
        let config = Arc::new(Mutex::new(DisplayConfig::default()));
        let stop_flag = Arc::new(AtomicBool::new(false));
        // Upstream EmulationGl::isFormatSupported blindly returns true for B8G8R8A8_UNORM while
        // ColorBufferGl::create passes GL_BGRA8_EXT to glTexImage2D, which Android GLES 3.2
        // drivers reject. Swizzle BGRA shm surfaces to core GLES3 RGBA8 (DRM_FORMAT_ABGR8888).
        let bgra_supported = false;

        let ctx = ServerContext {
            sender: Arc::clone(&sender),
            presenter,
            config: Arc::clone(&config),
            gpu_info,
            bgra_supported,
            events,
            stop_flag: Arc::clone(&stop_flag),
            wake_fd: Arc::clone(&wake_fd),
        };
        let label = socket_path.display().to_string();
        let thread = thread::Builder::new()
            .name("rosetta-display-ctrl".into())
            .spawn(move || server_loop(listener, ctx, &label))
            .map_err(|e| format!("spawn control thread: {e}"))?;

        Ok(Self {
            socket_path,
            sender,
            config,
            stop_flag,
            wake_fd,
            thread: Some(thread),
        })
    }

    pub fn update_configure(&self, cfg: DisplayConfig) {
        *self.config.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
        self.send_configure(cfg);
    }

    pub fn update_scale(&self, scale: f32) {
        let cfg = {
            let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
            guard.scale = scale;
            *guard
        };
        self.send_configure(cfg);
    }

    fn send_configure(&self, cfg: DisplayConfig) {
        self.sender.send_message(&pb::HostMessage {
            payload: Some(pb::host_message::Payload::Configure(pb::DisplayConfigure {
                width: cfg.width,
                height: cfg.height,
                refresh_mhz: cfg.refresh_mhz,
                scale: cfg.scale,
            })),
        });
    }

    pub fn send_visibility(&self, visible: bool) {
        self.sender.send_message(&pb::HostMessage {
            payload: Some(pb::host_message::Payload::Visibility(
                pb::VisibilityChanged { visible },
            )),
        });
    }

    pub fn send_clipboard(&self, mime_type: String, data: Vec<u8>) {
        self.sender.send_message(&pb::HostMessage {
            payload: Some(pb::host_message::Payload::ClipboardSet(pb::ClipboardSet {
                mime_type,
                data,
            })),
        });
    }

    pub fn send_ime_commit(
        &self,
        preedit_text: String,
        commit_text: String,
        clear_preedit: bool,
        delete_before: i32,
        delete_after: i32,
    ) {
        self.sender.send_message(&pb::HostMessage {
            payload: Some(pb::host_message::Payload::ImeCommit(pb::ImeCommit {
                preedit_text,
                commit_text,
                clear_preedit,
                delete_before,
                delete_after,
            })),
        });
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = fd_write(&*self.wake_fd, &1u64.to_ne_bytes());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.sender.set_client(None);
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ServerContext {
    sender: Arc<ControlSender>,
    presenter: Arc<VsyncPresenter>,
    config: Arc<Mutex<DisplayConfig>>,
    gpu_info: GpuDeviceInfo,
    bgra_supported: bool,
    events: Arc<dyn ControlEvents>,
    stop_flag: Arc<AtomicBool>,
    wake_fd: Arc<OwnedFd>,
}

fn bind_control_listener(path: &Path) -> Result<OwnedFd, String> {
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .map_err(|e| format!("control socket({}): {e}", path.display()))?;
    let addr =
        SocketAddrUnix::new(path).map_err(|e| format!("control addr({}): {e}", path.display()))?;
    bind(&fd, &addr).map_err(|e| format!("control bind({}): {e}", path.display()))?;
    listen(&fd, 4).map_err(|e| format!("control listen({}): {e}", path.display()))?;
    Ok(fd)
}

fn server_loop(listener: OwnedFd, ctx: ServerContext, label: &str) {
    let mut active_rx: Option<OwnedFd> = None;
    let mut shm = ShmPool::new(ctx.bgra_supported);
    let mut recv_buf = vec![0u8; MAX_CONTROL_PACKET];

    while !ctx.stop_flag.load(Ordering::Acquire) {
        let mut pfds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: ctx.wake_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: active_rx.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let nfds = if active_rx.is_some() { 3 } else { 2 };
        // SAFETY: `pfds` contains `nfds` initialized `pollfd` entries for this poll call.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, -1) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            warn!("control poll({label}) failed: {err}");
            break;
        }
        if ctx.stop_flag.load(Ordering::Acquire) || (pfds[1].revents & libc::POLLIN) != 0 {
            break;
        }
        if (pfds[0].revents & libc::POLLIN) != 0
            && let Ok(conn) = accept_with(&listener, SocketFlags::CLOEXEC)
        {
            match conn.try_clone() {
                Ok(tx_clone) => {
                    info!("control compositor connected on {label}");
                    ctx.presenter.clear_cached_scene();
                    shm.clear();
                    ctx.sender.set_client(Some(tx_clone));
                    active_rx = Some(conn);
                    ctx.events.on_connected(true);
                }
                Err(err) => warn!("control clone accepted fd failed: {err}"),
            }
        }
        if nfds == 3 && pfds[2].revents != 0 {
            let mut drop_client = false;
            if let Some(rx_fd) = active_rx.as_ref() {
                match recv(rx_fd, &mut recv_buf, RecvFlags::empty()) {
                    Ok((0, _)) => drop_client = true,
                    Ok((n, _)) => handle_packet(&recv_buf[..n], &ctx, &mut shm),
                    Err(rustix::io::Errno::AGAIN) | Err(rustix::io::Errno::INTR) => {}
                    Err(err) => {
                        warn!("control recv({label}) error: {err}");
                        drop_client = true;
                    }
                }
            }
            if drop_client || (pfds[2].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                info!("control compositor disconnected from {label}");
                active_rx = None;
                ctx.sender.set_client(None);
                ctx.presenter.clear_cached_scene();
                shm.clear();
                ctx.events.on_connected(false);
            }
        }
    }

    ctx.sender.set_client(None);
    shm.clear();
}

fn handle_packet(bytes: &[u8], ctx: &ServerContext, shm: &mut ShmPool) {
    let msg = match pb::GuestMessage::decode(bytes) {
        Ok(m) => m,
        Err(err) => {
            warn!(
                "failed to decode control GuestMessage ({} bytes): {err}",
                bytes.len()
            );
            return;
        }
    };
    match msg.payload {
        Some(pb::guest_message::Payload::Hello(hello)) => handle_hello(hello, ctx),
        Some(pb::guest_message::Payload::ShmCreate(req)) => handle_shm_create(req, ctx, shm),
        Some(pb::guest_message::Payload::ShmUpdate(req)) => {
            if req.x >= 0 && req.y >= 0 && req.width > 0 && req.height > 0 {
                shm.update(
                    req.buffer_id,
                    PixelRect {
                        x: req.x as usize,
                        y: req.y as usize,
                        width: req.width as usize,
                        height: req.height as usize,
                    },
                    req.offset as usize,
                    req.stride,
                );
            }
        }
        Some(pb::guest_message::Payload::ShmDestroy(req)) => {
            if let Some(cb_handle) = shm.destroy(req.buffer_id) {
                ctx.presenter.invalidate_cb(cb_handle);
            }
        }
        Some(pb::guest_message::Payload::Present(scene)) => handle_present(scene, ctx),
        Some(pb::guest_message::Payload::ClipboardSet(clip)) => {
            ctx.events.on_clipboard(clip.mime_type, clip.data);
        }
        Some(pb::guest_message::Payload::PointerLock(req)) => {
            ctx.events.on_pointer_lock(req.locked);
        }
        Some(pb::guest_message::Payload::ImeState(ime)) => {
            ctx.events.on_ime_state(
                ime.active,
                ime.cursor_x,
                ime.cursor_y,
                ime.cursor_width,
                ime.cursor_height,
            );
        }
        None => {}
    }
}

fn handle_hello(hello: pb::ClientHello, ctx: &ServerContext) {
    if hello.protocol_version != PROTOCOL_VERSION {
        warn!(
            "guest compositor protocol version {} != host {}",
            hello.protocol_version, PROTOCOL_VERSION
        );
    }
    let cfg = *ctx.config.lock().unwrap_or_else(|e| e.into_inner());
    ctx.sender.send_message(&pb::HostMessage {
        payload: Some(pb::host_message::Payload::Hello(pb::HostHello {
            protocol_version: PROTOCOL_VERSION,
            width: cfg.width,
            height: cfg.height,
            refresh_mhz: cfg.refresh_mhz,
            scale: cfg.scale,
            bgra_supported: ctx.bgra_supported,
            gpu_vendor: ctx.gpu_info.vendor.clone(),
            gpu_renderer: ctx.gpu_info.renderer.clone(),
            gpu_version: ctx.gpu_info.version.clone(),
        })),
    });
    ctx.sender.send_message(&pb::HostMessage {
        payload: Some(pb::host_message::Payload::Visibility(
            pb::VisibilityChanged {
                visible: ctx.presenter.is_attached(),
            },
        )),
    });
}

fn handle_shm_create(req: pb::ShmBufferCreate, ctx: &ServerContext, shm: &mut ShmPool) {
    let created = match shm.create(
        req.buffer_id,
        req.width,
        req.height,
        req.drm_fourcc,
        req.stride,
        req.size,
    ) {
        Ok(c) => c,
        Err(err) => {
            warn!("shm_create({}): {err}", req.buffer_id);
            ctx.sender.send_message(&pb::HostMessage {
                payload: Some(pb::host_message::Payload::ShmCreated(
                    pb::ShmBufferCreated {
                        buffer_id: req.buffer_id,
                        cb_handle: 0,
                        size: 0,
                        ok: false,
                    },
                )),
            });
            return;
        }
    };
    let reply = pb::HostMessage {
        payload: Some(pb::host_message::Payload::ShmCreated(
            pb::ShmBufferCreated {
                buffer_id: req.buffer_id,
                cb_handle: created.cb_handle,
                size: created.size,
                ok: true,
            },
        )),
    };
    if let Err(err) = ctx.sender.send_with_fd(&reply, created.fd.as_fd()) {
        warn!("send shm memfd for buffer {} failed: {err}", req.buffer_id);
        shm.destroy(req.buffer_id);
    }
}

fn handle_present(scene: pb::PresentScene, ctx: &ServerContext) {
    let mut layers = Vec::with_capacity(scene.layers.len());
    for l in scene.layers {
        let compose_mode = match ComposeMode::try_from(l.compose_mode) {
            Ok(ComposeMode::SolidColor) => ROSETTA_COMPOSE_SOLID_COLOR,
            _ => ROSETTA_COMPOSE_DEVICE,
        };
        let blend_mode = match BlendMode::try_from(l.blend_mode) {
            Ok(BlendMode::None) => ROSETTA_BLEND_NONE,
            _ => ROSETTA_BLEND_PREMULTIPLIED,
        };
        let rgba = l.color_rgba;
        layers.push(RosettaComposeLayer {
            cb_handle: l.cb_handle,
            compose_mode,
            dst_left: l.dst_left,
            dst_top: l.dst_top,
            dst_right: l.dst_right,
            dst_bottom: l.dst_bottom,
            src_left: l.src_left,
            src_top: l.src_top,
            src_right: l.src_right,
            src_bottom: l.src_bottom,
            blend_mode,
            alpha: l.alpha,
            color_r: ((rgba >> 24) & 0xff) as u8,
            color_g: ((rgba >> 16) & 0xff) as u8,
            color_b: ((rgba >> 8) & 0xff) as u8,
            color_a: (rgba & 0xff) as u8,
            transform: l.transform,
            flags: if l.direct_scanout {
                ROSETTA_LAYER_FLAG_DIRECT_SCANOUT
            } else {
                0
            },
        });
    }
    ctx.presenter.submit_scene(PendingScene {
        frame_seq: scene.frame_seq,
        layers,
    });
}
